//! Lane S2 integration tests: SAML SSO, SCIM, groups, service accounts, OIDC presets.
//! Needs Docker for Postgres (`RIGEL_DOCKER_TESTS=1`). The IdP is a fixture that signs
//! assertions with keys generated at test time.

mod common;
mod saml_fixture;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::*;
use http_body_util::BodyExt;
use rigel_server::identity::{effective_org_role, groups_of};
use rigel_server::rbac::OrgRole;
use saml_fixture::*;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

macro_rules! docker_test {
    ($name:ident, $body:expr) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            if !docker_enabled() {
                return;
            }
            #[allow(clippy::redundant_closure_call)]
            ($body)().await
        }
    };
}

struct W {
    app: TestApp,
    owner: Auth,
    org: String,
    key: IdpKey,
}

async fn world() -> W {
    let app = spawn_app().await;
    let owner = app.user("owner@corp.test").await;
    let org = app.create_org(&owner, "acme").await;
    app.verify_domain(&owner, &org, "corp.test").await;
    let key = ec_key();
    let w = W {
        app,
        owner,
        org,
        key,
    };
    w.saml_config(json!({})).await;
    w
}

impl W {
    async fn saml_config(&self, extra: Value) {
        let mut body = json!({
            "idp_entity_id": IDP,
            "sso_url": "https://idp.test/sso",
            "certificates": [self.key.cert_pem],
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        let r = self
            .app
            .put(
                &format!("/api/v1/orgs/{}/saml", self.org),
                &self.owner,
                body,
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }

    async fn post_form(&self, slug: &str, xml: &str, cookie: Option<&str>) -> Resp {
        let body = format!(
            "SAMLResponse={}&RelayState=x",
            url::form_urlencoded::byte_serialize(b64(xml).as_bytes()).collect::<String>()
        );
        let mut b = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/v1/saml/{slug}/acs"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        let resp = self
            .app
            .app
            .clone()
            .oneshot(b.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let (parts, body) = resp.into_parts();
        Resp {
            status: parts.status,
            headers: parts.headers,
            body: body.collect().await.unwrap().to_bytes().to_vec(),
        }
    }

    /// Start an SP-initiated login: (request id, binding cookie).
    async fn start(&self) -> (String, String) {
        let r = self.app.get("/api/v1/saml/acme/login", &Auth::None).await;
        assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
        let loc = r.headers[header::LOCATION].to_str().unwrap().to_string();
        assert!(
            loc.starts_with("https://idp.test/sso?SAMLRequest="),
            "{loc}"
        );
        let cookie = r.set_cookies()[0].split(';').next().unwrap().to_string();
        let id: String = sqlx::query_scalar(
            "SELECT request_id FROM saml_requests ORDER BY expires_at DESC LIMIT 1",
        )
        .fetch_one(&self.app.st.db)
        .await
        .unwrap();
        (id, cookie)
    }

    fn session_of(&self, r: &Resp) -> Auth {
        let c = r
            .set_cookies()
            .into_iter()
            .find(|c| c.starts_with("rigel_session=") || c.contains("session"))
            .expect("session cookie");
        Auth::Cookie(c.split(';').next().unwrap().to_string())
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(&self.app.st.db)
            .await
            .unwrap()
    }

    /// A full SP-initiated SAML login for `name_id`; returns the response.
    async fn saml_login(&self, name_id: &str, attrs: Vec<(String, Vec<String>)>) -> Resp {
        let (rid, cookie) = self.start().await;
        let mut p = P::new(name_id);
        p.in_response_to = Some(rid);
        p.attrs = attrs;
        self.post_form("acme", &response(&self.key, &p), Some(&cookie))
            .await
    }

    async fn csrf_session(&self, cookie_auth: &Auth) -> Auth {
        let Auth::Cookie(c) = cookie_auth else {
            panic!()
        };
        let me = self.app.get("/api/v1/auth/me", cookie_auth).await;
        assert_eq!(me.status, StatusCode::OK, "{}", me.text());
        Auth::Session {
            cookie: c.clone(),
            csrf: me.json()["csrf_token"].as_str().unwrap().to_string(),
        }
    }
}

// ---------------------------------------------------------------- SAML

docker_test!(saml_sp_initiated_login_jit_groups_and_replay, || async {
    let w = world().await;
    // Group mapping: IdP group "eng" -> org group granting member.
    let g = w
        .app
        .post(
            &format!("/api/v1/orgs/{}/groups", w.org),
            &w.owner,
            json!({"name": "Engineers", "role": "member"}),
        )
        .await;
    assert_eq!(g.status, StatusCode::CREATED, "{}", g.text());
    let gid = g.json()["id"].as_str().unwrap().to_string();
    let m = w
        .app
        .post(
            &format!("/api/v1/orgs/{}/group-mappings", w.org),
            &w.owner,
            json!({"provider": "saml", "external_group": "eng", "group_id": gid}),
        )
        .await;
    assert_eq!(m.status, StatusCode::CREATED, "{}", m.text());

    let (rid, cookie) = w.start().await;
    let mut p = P::new("alice@corp.test");
    p.in_response_to = Some(rid);
    p.attrs = vec![
        ("email".into(), vec!["alice@corp.test".into()]),
        ("name".into(), vec!["Alice A".into()]),
        ("groups".into(), vec!["eng".into(), "unmapped".into()]),
    ];
    let xml = response(&w.key, &p);
    let r = w.post_form("acme", &xml, Some(&cookie)).await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
    let s = w.session_of(&r);
    let me = w.app.get("/api/v1/auth/me", &s).await;
    assert_eq!(me.status, StatusCode::OK, "{}", me.text());
    assert_eq!(me.json()["user"]["email"], "alice@corp.test");
    assert_eq!(me.json()["orgs"][0]["role"], "viewer");
    let uid: Uuid = me.json()["user"]["id"].as_str().unwrap().parse().unwrap();
    let org: Uuid = w.org.parse().unwrap();
    // Keyed by (org, issuer, NameID).
    let provider: String = sqlx::query_scalar("SELECT provider FROM identities WHERE user_id = $1")
        .bind(uid)
        .fetch_one(&w.app.st.db)
        .await
        .unwrap();
    assert_eq!(provider, format!("saml:{org}:{IDP}"));
    // Group data for S3's checks, and the role grant.
    let gs = groups_of(&w.app.st.db, uid, org).await.unwrap();
    assert_eq!(gs.len(), 1);
    assert_eq!(gs[0].name, "Engineers");
    assert_eq!(
        effective_org_role(&w.app.st.db, uid, org).await.unwrap(),
        Some(OrgRole::Developer)
    );

    // Replay of the very same response is rejected (and so is a new request id reuse).
    let again = w.post_form("acme", &xml, Some(&cookie)).await;
    assert_eq!(again.status, StatusCode::UNAUTHORIZED);
    assert_eq!(w.count("SELECT count(*) FROM sessions").await, 1 + 1); // owner + alice

    // Next login without the group claim drops the SAML-sourced membership.
    let r2 = w.saml_login("alice@corp.test", vec![]).await;
    assert_eq!(r2.status, StatusCode::FOUND, "{}", r2.text());
    assert!(groups_of(&w.app.st.db, uid, org).await.unwrap().is_empty());
    assert_eq!(
        effective_org_role(&w.app.st.db, uid, org).await.unwrap(),
        Some(OrgRole::Viewer)
    );
});

docker_test!(saml_flow_rejections, || async {
    let w = world().await;

    // Local account with the same email is never linked by a SAML assertion.
    w.app.user("bob@corp.test").await;
    let r = w.saml_login("bob@corp.test", vec![]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(w.count("SELECT count(*) FROM identities").await, 0);

    // Unverified domain: no JIT.
    let r = w.saml_login("eve@other.test", vec![]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        w.count("SELECT count(*) FROM users WHERE email = 'eve@other.test'")
            .await,
        0
    );

    // Unsolicited (IdP-initiated) responses are off by default.
    let mut p = P::new("carol@corp.test");
    let r = w.post_form("acme", &response(&w.key, &p), None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());

    // Unknown InResponseTo.
    let (_, cookie) = w.start().await;
    p.in_response_to = Some("_nonexistent".into());
    let r = w
        .post_form("acme", &response(&w.key, &p), Some(&cookie))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Missing / wrong browser binding cookie.
    let (rid, cookie) = w.start().await;
    let mut p = P::new("carol@corp.test");
    p.in_response_to = Some(rid.clone());
    let xml = response(&w.key, &p);
    let r = w.post_form("acme", &xml, None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // The failed attempt consumed the assertion id: even the right browser is refused now.
    let r = w.post_form("acme", &xml, Some(&cookie)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let (rid, _cookie) = w.start().await;
    let mut p = P::new("carol@corp.test");
    p.in_response_to = Some(rid);
    let r = w
        .post_form("acme", &response(&w.key, &p), Some("rigel_saml=wrong"))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // A request id is single use.
    let (rid, cookie) = w.start().await;
    let mut p1 = P::new("carol@corp.test");
    p1.in_response_to = Some(rid.clone());
    let ok = w
        .post_form("acme", &response(&w.key, &p1), Some(&cookie))
        .await;
    assert_eq!(ok.status, StatusCode::FOUND, "{}", ok.text());
    let mut p2 = P::new("carol@corp.test");
    p2.in_response_to = Some(rid);
    let r = w
        .post_form("acme", &response(&w.key, &p2), Some(&cookie))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Wrong-key and unsigned responses never create anything.
    let before = w.count("SELECT count(*) FROM users").await;
    let (rid, cookie) = w.start().await;
    let mut p = P::new("mallory@corp.test");
    p.in_response_to = Some(rid);
    let r = w
        .post_form("acme", &response(&ec_key(), &p), Some(&cookie))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let (rid, cookie) = w.start().await;
    let mut p = P::new("mallory@corp.test");
    p.in_response_to = Some(rid);
    p.signed = Signed::Nothing;
    let r = w
        .post_form("acme", &response(&w.key, &p), Some(&cookie))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(w.count("SELECT count(*) FROM users").await, before);

    // Another org's SSO endpoint does not accept this org's IdP.
    let other = w.app.user("owner2@corp2.test").await;
    let oid = w.app.create_org(&other, "globex").await;
    let _ = oid;
    let (_, _) = w.start().await;
    let r = w
        .post_form("globex", &response(&w.key, &P::new("x@corp.test")), None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND); // no SAML configured for globex
});

docker_test!(saml_idp_initiated_opt_in_and_replay, || async {
    let w = world().await;
    w.saml_config(json!({"allow_idp_initiated": true})).await;
    let p = P::new("dave@corp.test");
    let xml = response(&w.key, &p);
    let r = w.post_form("acme", &xml, None).await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
    let again = w.post_form("acme", &xml, None).await;
    assert_eq!(again.status, StatusCode::UNAUTHORIZED);
});

docker_test!(saml_metadata_and_config_api, || async {
    let w = world().await;
    let r = w.app.get("/api/v1/saml/acme/metadata", &Auth::None).await;
    assert_eq!(r.status, StatusCode::OK);
    let t = r.text();
    assert!(t.contains(&format!("entityID=\"{SP}\"")), "{t}");
    assert!(t.contains(&format!("Location=\"{ACS}\"")));
    assert!(t.contains("WantAssertionsSigned=\"true\""));
    assert_eq!(
        w.app
            .get("/api/v1/saml/nope/metadata", &Auth::None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    let cfg = w
        .app
        .get(&format!("/api/v1/orgs/{}/saml", w.org), &w.owner)
        .await;
    assert_eq!(cfg.status, StatusCode::OK);
    assert_eq!(
        cfg.json()["certificate_fingerprints"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(cfg.json()["allow_idp_initiated"], false);
    assert!(!cfg.text().contains("BEGIN CERTIFICATE"));

    // Metadata import.
    let der_b64: String = w
        .key
        .cert_pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect();
    let md = format!(
        "<md:EntityDescriptor xmlns:md=\"urn:oasis:names:tc:SAML:2.0:metadata\" entityID=\"https://idp2.test/e\">\
<md:IDPSSODescriptor protocolSupportEnumeration=\"urn:oasis:names:tc:SAML:2.0:protocol\">\
<md:KeyDescriptor use=\"signing\"><ds:KeyInfo xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\"><ds:X509Data>\
<ds:X509Certificate>{der_b64}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></md:KeyDescriptor>\
<md:SingleSignOnService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect\" Location=\"https://idp2.test/sso\"/>\
</md:IDPSSODescriptor></md:EntityDescriptor>"
    );
    let r = w
        .app
        .put(
            &format!("/api/v1/orgs/{}/saml", w.org),
            &w.owner,
            json!({"idp_metadata_xml": md}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["idp_entity_id"], "https://idp2.test/e");
    assert_eq!(r.json()["sso_url"], "https://idp2.test/sso");

    // Validation and authorization.
    let bad = w
        .app
        .put(
            &format!("/api/v1/orgs/{}/saml", w.org),
            &w.owner,
            json!({"idp_entity_id": IDP, "sso_url": "https://idp.test/sso", "certificates": ["not a cert"]}),
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    let member = w.app.user("member@corp.test").await;
    w.app
        .add_member(&w.owner, &w.org, "member@corp.test", "admin")
        .await;
    let r = w
        .app
        .get(&format!("/api/v1/orgs/{}/saml", w.org), &member)
        .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "admins cannot read SSO config"
    );
    let outsider = w.app.user("out@elsewhere.test").await;
    let r = w
        .app
        .get(&format!("/api/v1/orgs/{}/saml", w.org), &outsider)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
});

// ---------------------------------------------------------------- SCIM

struct Scim<'a> {
    w: &'a W,
    bearer: String,
}

impl Scim<'_> {
    async fn call(&self, m: Method, path: &str, body: Option<Value>) -> Resp {
        let h = format!("Bearer {}", self.bearer);
        self.w
            .app
            .req_h(
                m,
                &format!("/scim/v2{path}"),
                &Auth::None,
                body,
                &[("authorization", &h)],
            )
            .await
    }
    async fn get(&self, path: &str) -> Resp {
        self.call(Method::GET, path, None).await
    }
    async fn post(&self, path: &str, b: Value) -> Resp {
        self.call(Method::POST, path, Some(b)).await
    }
    async fn patch(&self, path: &str, b: Value) -> Resp {
        self.call(Method::PATCH, path, Some(b)).await
    }
}

async fn scim_token(w: &W, org: &str, who: &Auth) -> String {
    let r = w
        .app
        .post(
            &format!("/api/v1/orgs/{org}/scim/tokens"),
            who,
            json!({"name": "idp", "expires_in_days": 30}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    r.json()["token"].as_str().unwrap().to_string()
}

fn patch_ops(ops: Value) -> Value {
    json!({"schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"], "Operations": ops})
}

docker_test!(
    scim_users_conformance_and_deprovision_revokes_access,
    || async {
        let w = world().await;
        let tok = scim_token(&w, &w.org, &w.owner).await;
        assert!(tok.starts_with("scim_"));
        let s = Scim { w: &w, bearer: tok };

        // Auth.
        let r = w
            .app
            .req_h(Method::GET, "/scim/v2/Users", &Auth::None, None, &[])
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        let bad = Scim {
            w: &w,
            bearer: "scim_nope".into(),
        };
        assert_eq!(bad.get("/Users").await.status, StatusCode::UNAUTHORIZED);
        // A personal API token is not a SCIM token.
        let api = w.app.token(&w.owner, "admin").await;
        let Auth::Bearer(t) = api else { panic!() };
        assert_eq!(
            Scim { w: &w, bearer: t }.get("/Users").await.status,
            StatusCode::UNAUTHORIZED
        );

        // Create.
        let r = s
        .post(
            "/Users",
            json!({"schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
                   "userName": "carol@corp.test", "externalId": "ext-1",
                   "name": {"formatted": "Carol C"}, "emails": [{"value": "Carol@corp.test", "primary": true}],
                   "active": true}),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        assert!(
            r.headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("application/scim+json")
        );
        let u = r.json();
        let id = u["id"].as_str().unwrap().to_string();
        assert_eq!(u["userName"], "carol@corp.test");
        assert_eq!(u["emails"][0]["value"], "carol@corp.test");
        assert_eq!(u["active"], true);
        assert_eq!(u["meta"]["resourceType"], "User");
        assert_eq!(
            w.count("SELECT count(*) FROM org_members WHERE source = 'scim'")
                .await,
            1
        );

        // Conflicts and validation.
        assert_eq!(
            s.post("/Users", json!({"userName": "carol@corp.test"}))
                .await
                .status,
            StatusCode::CONFLICT
        );
        w.app.user("existing@corp.test").await;
        let r = s
            .post("/Users", json!({"userName": "existing@corp.test"}))
            .await;
        assert_eq!(
            r.status,
            StatusCode::CONFLICT,
            "existing accounts are never adopted"
        );
        assert_eq!(r.json()["scimType"], "uniqueness");
        let r = s
            .post("/Users", json!({"userName": "zed@unverified.test"}))
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        assert_eq!(
            r.json()["schemas"][0],
            "urn:ietf:params:scim:api:messages:2.0:Error"
        );
        assert_eq!(
            s.post("/Users", json!({"nope": 1})).await.status,
            StatusCode::BAD_REQUEST
        );

        // Get, filter, pagination.
        assert_eq!(
            s.get(&format!("/Users/{id}")).await.json()["externalId"],
            "ext-1"
        );
        for n in ["d1", "d2", "d3"] {
            let r = s
                .post("/Users", json!({"userName": format!("{n}@corp.test")}))
                .await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        }
        let f = s
            .get("/Users?filter=userName%20eq%20%22CAROL%40corp.test%22")
            .await;
        assert_eq!(f.status, StatusCode::OK, "{}", f.text());
        assert_eq!(f.json()["totalResults"], 1);
        assert_eq!(f.json()["Resources"][0]["id"], id);
        let none = s
            .get("/Users?filter=userName%20eq%20%22nobody%40corp.test%22")
            .await;
        assert_eq!(none.json()["totalResults"], 0);
        assert_eq!(
            s.get("/Users?filter=userName%20co%20%22a%22").await.json()["scimType"],
            "invalidFilter"
        );
        let p1 = s.get("/Users?startIndex=1&count=2").await.json();
        assert_eq!(p1["totalResults"], 4);
        assert_eq!(p1["itemsPerPage"], 2);
        let p2 = s.get("/Users?startIndex=3&count=2").await.json();
        assert_eq!(p2["Resources"].as_array().unwrap().len(), 2);
        assert_ne!(p1["Resources"][0]["id"], p2["Resources"][0]["id"]);

        // PATCH attributes.
        let r = s
            .patch(
                &format!("/Users/{id}"),
                patch_ops(json!([
                    {"op": "replace", "path": "displayName", "value": "Carol Chen"},
                    {"op": "Replace", "value": {"externalId": "ext-2"}},
                ])),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.json()["displayName"], "Carol Chen");
        assert_eq!(r.json()["externalId"], "ext-2");
        assert_eq!(
            s.patch(&format!("/Users/{id}"), json!({"Operations": []}))
                .await
                .status,
            StatusCode::BAD_REQUEST
        );

        // Carol signs in through SAML (linked by the SCIM record, JIT is not needed).
        w.saml_config(json!({"jit_enabled": false})).await;
        let r = w.saml_login("carol@corp.test", vec![]).await;
        assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
        let session = w.session_of(&r);
        let sess = w.csrf_session(&session).await;
        let tok = w
            .app
            .post(
                "/api/v1/tokens",
                &sess,
                json!({"name": "ci", "scope": "read"}),
            )
            .await;
        assert_eq!(tok.status, StatusCode::CREATED, "{}", tok.text());
        let carol_token = Auth::Bearer(tok.json()["token"].as_str().unwrap().to_string());
        assert_eq!(
            w.app.get("/api/v1/auth/me", &carol_token).await.status,
            StatusCode::OK
        );
        assert_eq!(
            w.app.get("/api/v1/auth/me", &session).await.status,
            StatusCode::OK
        );
        let org_path = format!("/api/v1/orgs/{}", w.org);
        assert_eq!(w.app.get(&org_path, &session).await.status, StatusCode::OK);

        // Deprovision: sessions and tokens are revoked, membership is gone, account disabled.
        let r = s
            .patch(
                &format!("/Users/{id}"),
                patch_ops(json!([{"op": "replace", "path": "active", "value": "False"}])),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.json()["active"], false);
        assert_eq!(
            w.app.get("/api/v1/auth/me", &session).await.status,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            w.app.get("/api/v1/auth/me", &carol_token).await.status,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
        w.count("SELECT count(*) FROM org_members m JOIN users u ON u.id = m.user_id WHERE u.email = 'carol@corp.test'").await,
        0
    );
        assert_eq!(
            w.count("SELECT count(*) FROM users WHERE email = 'carol@corp.test' AND disabled")
                .await,
            1
        );
        // ... and she cannot come back through SAML while deactivated.
        let r = w.saml_login("carol@corp.test", vec![]).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());

        // Reactivation restores access (a fresh login is required).
        let r = s
            .patch(
                &format!("/Users/{id}"),
                patch_ops(json!([{"op": "replace", "path": "active", "value": true}])),
            )
            .await;
        assert_eq!(r.json()["active"], true);
        assert_eq!(
            w.app.get("/api/v1/auth/me", &session).await.status,
            StatusCode::UNAUTHORIZED
        );
        let r = w.saml_login("carol@corp.test", vec![]).await;
        assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());

        // DELETE deprovisions and forgets the SCIM record.
        let r = s.call(Method::DELETE, &format!("/Users/{id}"), None).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT);
        assert_eq!(
            s.get(&format!("/Users/{id}")).await.status,
            StatusCode::NOT_FOUND
        );
        let r = w.saml_login("carol@corp.test", vec![]).await;
        assert_eq!(
            r.status,
            StatusCode::FORBIDDEN,
            "deleted users cannot sign in: {}",
            r.text()
        );
    }
);

docker_test!(scim_groups_and_role_grants, || async {
    let w = world().await;
    let s = Scim {
        w: &w,
        bearer: scim_token(&w, &w.org, &w.owner).await,
    };
    let mut ids = vec![];
    for n in ["u1", "u2"] {
        let r = s
            .post("/Users", json!({"userName": format!("{n}@corp.test")}))
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        ids.push(r.json()["id"].as_str().unwrap().to_string());
    }
    let r = s
        .post(
            "/Groups",
            json!({"schemas": ["urn:ietf:params:scim:schemas:core:2.0:Group"],
                   "displayName": "Platform", "members": [{"value": ids[0]}]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let gid = r.json()["id"].as_str().unwrap().to_string();
    assert_eq!(r.json()["members"].as_array().unwrap().len(), 1);
    assert_eq!(
        s.post("/Groups", json!({"displayName": "platform"}))
            .await
            .status,
        StatusCode::CONFLICT
    );

    // Filter, add and remove members.
    assert_eq!(
        s.get("/Groups?filter=displayName%20eq%20%22Platform%22")
            .await
            .json()["totalResults"],
        1
    );
    let r = s
        .patch(
            &format!("/Groups/{gid}"),
            patch_ops(json!([{"op": "add", "path": "members", "value": [{"value": ids[1]}]}])),
        )
        .await;
    assert_eq!(r.json()["members"].as_array().unwrap().len(), 2);
    let r = s
        .patch(
            &format!("/Groups/{gid}"),
            patch_ops(
                json!([{"op": "remove", "path": format!("members[value eq \"{}\"]", ids[0])}]),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["members"].as_array().unwrap().len(), 1);
    // A member from another tenant is not accepted.
    let r = s
        .patch(
            &format!("/Groups/{gid}"),
            patch_ops(
                json!([{"op": "add", "path": "members", "value": [{"value": Uuid::new_v4()}]}]),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // The org owner grants a role to the SCIM group; its members follow.
    let r = w
        .app
        .patch(
            &format!("/api/v1/orgs/{}/groups/{gid}", w.org),
            &w.owner,
            json!({"role": "admin"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let org: Uuid = w.org.parse().unwrap();
    let u2: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'u2@corp.test'")
        .fetch_one(&w.app.st.db)
        .await
        .unwrap();
    assert_eq!(
        effective_org_role(&w.app.st.db, u2, org).await.unwrap(),
        Some(OrgRole::Admin)
    );
    let u1: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = 'u1@corp.test'")
        .fetch_one(&w.app.st.db)
        .await
        .unwrap();
    assert_eq!(
        effective_org_role(&w.app.st.db, u1, org).await.unwrap(),
        Some(OrgRole::Viewer)
    );
    // SCIM groups cannot be edited by hand.
    let r = w
        .app
        .put(
            &format!("/api/v1/orgs/{}/groups/{gid}/members/{u1}", w.org),
            &w.owner,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Deleting the group ends the grant.
    let r = s
        .call(Method::DELETE, &format!("/Groups/{gid}"), None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        effective_org_role(&w.app.st.db, u2, org).await.unwrap(),
        Some(OrgRole::Viewer)
    );
});

docker_test!(scim_tenant_isolation, || async {
    let w = world().await;
    let other_owner = w.app.user("owner@globex.test").await;
    let other_org = w.app.create_org(&other_owner, "globex").await;
    w.app
        .verify_domain(&other_owner, &other_org, "globex.test")
        .await;
    let a = Scim {
        w: &w,
        bearer: scim_token(&w, &w.org, &w.owner).await,
    };
    let b = Scim {
        w: &w,
        bearer: scim_token(&w, &other_org, &other_owner).await,
    };

    let ua = a
        .post("/Users", json!({"userName": "ann@corp.test"}))
        .await
        .json();
    let ub = b
        .post("/Users", json!({"userName": "bea@globex.test"}))
        .await
        .json();
    let ga = a
        .post("/Groups", json!({"displayName": "A-Team"}))
        .await
        .json();
    let (ua, ub, ga) = (
        ua["id"].as_str().unwrap().to_string(),
        ub["id"].as_str().unwrap().to_string(),
        ga["id"].as_str().unwrap().to_string(),
    );

    // B sees only B.
    assert_eq!(b.get("/Users").await.json()["totalResults"], 1);
    assert_eq!(
        b.get(&format!("/Users/{ua}")).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        b.get(&format!("/Groups/{ga}")).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        b.get("/Users?filter=userName%20eq%20%22ann%40corp.test%22")
            .await
            .json()["totalResults"],
        0
    );
    // B cannot modify or delete A's resources, nor put A's users in B's groups.
    assert_eq!(
        b.patch(
            &format!("/Users/{ua}"),
            patch_ops(json!([{"op":"replace","path":"active","value":false}]))
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        b.call(Method::DELETE, &format!("/Users/{ua}"), None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let gb = b
        .post("/Groups", json!({"displayName": "B-Team"}))
        .await
        .json();
    let r = b
        .patch(
            &format!("/Groups/{}", gb["id"].as_str().unwrap()),
            patch_ops(json!([{"op": "add", "path": "members", "value": [{"value": ua}]}])),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // A is untouched, and A's domain rules do not apply to B.
    assert_eq!(a.get(&format!("/Users/{ua}")).await.json()["active"], true);
    assert_eq!(
        b.post("/Users", json!({"userName": "x@corp.test"}))
            .await
            .status,
        StatusCode::BAD_REQUEST,
        "corp.test is verified for acme only"
    );
    assert_eq!(
        a.get(&format!("/Users/{ub}")).await.status,
        StatusCode::NOT_FOUND
    );

    // Admin APIs: A's owner cannot manage B's tokens or config.
    let r = w
        .app
        .get(&format!("/api/v1/orgs/{other_org}/scim/tokens"), &w.owner)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = w
        .app
        .post(
            &format!("/api/v1/orgs/{other_org}/scim/tokens"),
            &w.owner,
            json!({"name": "x"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Revoking a token ends access immediately; a disabled org switch does too.
    let listed = w
        .app
        .get(&format!("/api/v1/orgs/{}/scim/tokens", w.org), &w.owner)
        .await
        .json();
    let tid = listed[0]["id"].as_str().unwrap().to_string();
    assert!(listed[0].get("token").is_none(), "secrets are never listed");
    let r = w
        .app
        .delete(
            &format!("/api/v1/orgs/{}/scim/tokens/{tid}", w.org),
            &w.owner,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(a.get("/Users").await.status, StatusCode::UNAUTHORIZED);
    // Tokens can also be switched off with the org setting.
    let r = w
        .app
        .put(
            &format!("/api/v1/orgs/{other_org}/scim"),
            &other_owner,
            json!({"enabled": false, "default_role": "viewer"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(b.get("/Users").await.status, StatusCode::UNAUTHORIZED);
});

// ---------------------------------------------------------------- groups API

docker_test!(manual_groups_roles_and_isolation, || async {
    let w = world().await;
    let org: Uuid = w.org.parse().unwrap();
    w.app.user("v@corp.test").await;
    w.app
        .add_member(&w.owner, &w.org, "v@corp.test", "viewer")
        .await;
    let v = w
        .app
        .login("v@corp.test", "correct-horse-battery")
        .await
        .unwrap();
    let vid: Uuid = w.app.user_id(&v).await.parse().unwrap();

    let g = w
        .app
        .post(
            &format!("/api/v1/orgs/{}/groups", w.org),
            &w.owner,
            json!({"name": "Ops", "role": "admin"}),
        )
        .await;
    assert_eq!(g.status, StatusCode::CREATED, "{}", g.text());
    let gid = g.json()["id"].as_str().unwrap().to_string();
    // Owner role cannot be granted through a group.
    let r = w
        .app
        .post(
            &format!("/api/v1/orgs/{}/groups", w.org),
            &w.owner,
            json!({"name": "Own", "role": "owner"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // A viewer cannot manage groups.
    let r = w
        .app
        .post(
            &format!("/api/v1/orgs/{}/groups", w.org),
            &v,
            json!({"name": "X"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let r = w
        .app
        .put(
            &format!("/api/v1/orgs/{}/groups/{gid}/members/{vid}", w.org),
            &w.owner,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert_eq!(
        effective_org_role(&w.app.st.db, vid, org).await.unwrap(),
        Some(OrgRole::Admin)
    );
    assert_eq!(groups_of(&w.app.st.db, vid, org).await.unwrap().len(), 1);
    let r = w
        .app
        .delete(
            &format!("/api/v1/orgs/{}/groups/{gid}/members/{vid}", w.org),
            &w.owner,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        effective_org_role(&w.app.st.db, vid, org).await.unwrap(),
        Some(OrgRole::Viewer)
    );

    // Tenant isolation: another org's owner sees none of this and cannot map into it.
    let other = w.app.user("o@globex.test").await;
    let other_org = w.app.create_org(&other, "globex").await;
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}/groups/{gid}", other_org), &other)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}/groups", w.org), &other)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let r = w
        .app
        .post(
            &format!("/api/v1/orgs/{other_org}/group-mappings"),
            &other,
            json!({"provider": "saml", "external_group": "x", "group_id": gid}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::NOT_FOUND,
        "cannot map to another org's group"
    );
    // A user who left the org has no groups.
    let r = w
        .app
        .put(
            &format!("/api/v1/orgs/{}/groups/{gid}/members/{vid}", w.org),
            &w.owner,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    sqlx::query("DELETE FROM org_members WHERE user_id = $1")
        .bind(vid)
        .execute(&w.app.st.db)
        .await
        .unwrap();
    assert!(groups_of(&w.app.st.db, vid, org).await.unwrap().is_empty());
    assert_eq!(
        effective_org_role(&w.app.st.db, vid, org).await.unwrap(),
        None
    );
});

// ---------------------------------------------------------------- service accounts

docker_test!(service_accounts_scoping_rotation_and_isolation, || async {
    let w = world().await;
    let base = format!("/api/v1/orgs/{}/service-accounts", w.org);
    let r = w
        .app
        .post(&base, &w.owner, json!({"name": "ci", "description": "CI"}))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let sa = r.json()["id"].as_str().unwrap().to_string();
    assert_eq!(
        w.app
            .post(&base, &w.owner, json!({"name": "CI"}))
            .await
            .status,
        StatusCode::CONFLICT
    );
    // Expiry is mandatory and bounded.
    let tp = format!("{base}/{sa}/tokens");
    assert!(
        w.app
            .post(&tp, &w.owner, json!({"name": "t", "scope": "read"}))
            .await
            .status
            .is_client_error()
    );
    assert_eq!(
        w.app
            .post(
                &tp,
                &w.owner,
                json!({"name": "t", "scope": "read", "expires_in_days": 4000})
            )
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let r = w
        .app
        .post(
            &tp,
            &w.owner,
            json!({"name": "read-only", "scope": "read", "expires_in_days": 30}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let secret = r.json()["token"].as_str().unwrap().to_string();
    let tid = r.json()["id"].as_str().unwrap().to_string();
    let tok = Auth::Bearer(secret.clone());

    // Scope ceiling and the service_account role: read works; a service account never
    // creates workspaces, even with a write token.
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}", w.org), &tok)
            .await
            .status,
        StatusCode::OK
    );
    let wr = w
        .app
        .post(
            &tp,
            &w.owner,
            json!({"name": "writer", "scope": "write", "expires_in_days": 7}),
        )
        .await
        .json();
    let wtok = Auth::Bearer(wr["token"].as_str().unwrap().to_string());
    let r = w
        .app
        .post(
            &format!("/api/v1/orgs/{}/workspaces", w.org),
            &wtok,
            json!({"name": "ws"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // With a workspace grant the write token may edit, the read token may not.
    let ws = w
        .app
        .post(
            &format!("/api/v1/orgs/{}/workspaces", w.org),
            &w.owner,
            json!({"name": "ws"}),
        )
        .await
        .json()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let sa_uid: Uuid =
        sqlx::query_scalar("SELECT user_id FROM service_accounts WHERE id = $1::uuid")
            .bind(&sa)
            .fetch_one(&w.app.st.db)
            .await
            .unwrap();
    let r = w
        .app
        .put(
            &format!("/api/v1/orgs/{}/workspaces/{ws}/members/{sa_uid}", w.org),
            &w.owner,
            json!({"role": "editor"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let wsp = format!("/api/v1/orgs/{}/workspaces/{ws}", w.org);
    assert_eq!(
        w.app
            .patch(&wsp, &wtok, json!({"description": "x"}))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        w.app
            .patch(&wsp, &tok, json!({"description": "x"}))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        w.app.get(&base, &wtok).await.status,
        StatusCode::FORBIDDEN,
        "no account management"
    );
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}/audit", w.org), &wtok)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    // Tokens cannot mint tokens.
    assert_eq!(
        w.app
            .post(
                "/api/v1/tokens",
                &tok,
                json!({"name": "x", "scope": "read"})
            )
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        w.app
            .post(
                &tp,
                &tok,
                json!({"name": "x", "scope": "read", "expires_in_days": 1})
            )
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // Org isolation: the token is useless against another org.
    let other = w.app.user("o@globex.test").await;
    let other_org = w.app.create_org(&other, "globex").await;
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{other_org}"), &tok)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.app
            .get(
                &format!("/api/v1/orgs/{other_org}/service-accounts"),
                &w.owner
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        w.app
            .post(
                &format!("/api/v1/orgs/{other_org}/service-accounts/{sa}/tokens"),
                &other,
                json!({"name": "x", "scope": "read", "expires_in_days": 1})
            )
            .await
            .status,
        StatusCode::NOT_FOUND,
        "another org's admin cannot mint tokens for this account"
    );

    // Listing: no secrets, last-used is tracked.
    let l = w.app.get(&tp, &w.owner).await;
    assert_eq!(l.status, StatusCode::OK);
    assert!(!l.text().contains(&secret));
    let first = l
        .json()
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == tid)
        .cloned()
        .unwrap();
    assert!(first["last_used_at"].is_string());
    assert!(first["expires_at"].is_string());

    // Rotation: old stops, new starts, scope is preserved.
    let r = w
        .app
        .post(&format!("{tp}/{tid}/rotate"), &w.owner, json!({}))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let rotated = Auth::Bearer(r.json()["token"].as_str().unwrap().to_string());
    assert_eq!(r.json()["scope"], "read");
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}", w.org), &tok)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}", w.org), &rotated)
            .await
            .status,
        StatusCode::OK
    );

    // Expiry.
    sqlx::query("UPDATE api_tokens SET expires_at = now() - interval '1 minute' WHERE service_account_id = $1::uuid AND scope = 'read'")
        .bind(&sa)
        .execute(&w.app.st.db)
        .await
        .unwrap();
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}", w.org), &rotated)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    // Revoke, disable, delete.
    let wtid = wr["id"].as_str().unwrap();
    assert_eq!(
        w.app.delete(&format!("{tp}/{wtid}"), &w.owner).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}", w.org), &wtok)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let t3 = w
        .app
        .post(
            &tp,
            &w.owner,
            json!({"name": "t3", "scope": "admin", "expires_in_days": 1}),
        )
        .await
        .json();
    let t3 = Auth::Bearer(t3["token"].as_str().unwrap().to_string());
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}", w.org), &t3)
            .await
            .status,
        StatusCode::OK
    );
    let r = w
        .app
        .patch(&format!("{base}/{sa}"), &w.owner, json!({"disabled": true}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}", w.org), &t3)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        w.app
            .post(
                &tp,
                &w.owner,
                json!({"name": "t4", "scope": "read", "expires_in_days": 1})
            )
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let r = w
        .app
        .patch(
            &format!("{base}/{sa}"),
            &w.owner,
            json!({"disabled": false}),
        )
        .await;
    assert_eq!(r.json()["disabled_at"], Value::Null);
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}", w.org), &t3)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        w.app.delete(&format!("{base}/{sa}"), &w.owner).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        w.app
            .get(&format!("/api/v1/orgs/{}", w.org), &t3)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(w.count("SELECT count(*) FROM service_accounts").await, 0);
});

// ---------------------------------------------------------------- OIDC presets

docker_test!(oidc_presets, || async {
    let w = world().await;
    let r = w.app.get("/api/v1/oidc/presets", &Auth::None).await;
    assert_eq!(r.status, StatusCode::OK);
    let ids: Vec<String> = r
        .json()
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids, ["okta", "entra", "keycloak", "auth0", "generic"]);

    let path = format!("/api/v1/orgs/{}/oidc/preset", w.org);
    let r = w
        .app
        .put(&path, &w.owner, json!({"preset": "okta", "params": {"domain": "dev-1.okta.com"}, "client_id": "cid", "client_secret": "s3cr3t-value"}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["issuer"], "https://dev-1.okta.com/oauth2/default");
    assert_eq!(r.json()["groups_claim"], "groups");
    let cfg = w
        .app
        .get(&format!("/api/v1/orgs/{}/oidc", w.org), &w.owner)
        .await;
    assert_eq!(
        cfg.json()["issuer"],
        "https://dev-1.okta.com/oauth2/default"
    );
    assert!(!cfg.text().contains("s3cr3t-value"));

    let r = w
        .app
        .put(&path, &w.owner, json!({"preset": "entra", "params": {"tenant": "common"}, "client_id": "c", "client_secret": "s"}))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = w
        .app
        .put(&path, &w.owner, json!({"preset": "keycloak", "params": {"host": "sso.example.com", "realm": "acme"}, "client_id": "c", "client_secret": "s", "groups_claim": "realm_access.roles"}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["groups_claim"], "realm_access.roles");
    // Admins cannot change SSO.
    w.app.user("adm@corp.test").await;
    w.app
        .add_member(&w.owner, &w.org, "adm@corp.test", "admin")
        .await;
    let adm = w
        .app
        .login("adm@corp.test", "correct-horse-battery")
        .await
        .unwrap();
    let r = w
        .app
        .put(&path, &adm, json!({"preset": "auth0", "params": {"domain": "x.auth0.com"}, "client_id": "c", "client_secret": "s"}))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
});

// ---------------------------------------------------------------- secrets never leak

docker_test!(no_secrets_in_audit, || async {
    let w = world().await;
    let scim = scim_token(&w, &w.org, &w.owner).await;
    let s = Scim {
        w: &w,
        bearer: scim.clone(),
    };
    assert_eq!(
        s.post("/Users", json!({"userName": "leak@corp.test"}))
            .await
            .status,
        StatusCode::CREATED
    );
    let sa = w
        .app
        .post(
            &format!("/api/v1/orgs/{}/service-accounts", w.org),
            &w.owner,
            json!({"name": "bot"}),
        )
        .await
        .json();
    let sa_id = sa["id"].as_str().unwrap();
    let t = w
        .app
        .post(
            &format!("/api/v1/orgs/{}/service-accounts/{sa_id}/tokens", w.org),
            &w.owner,
            json!({"name": "k", "scope": "read", "expires_in_days": 5}),
        )
        .await
        .json();
    let sa_secret = t["token"].as_str().unwrap().to_string();
    let rot = w
        .app
        .post(
            &format!(
                "/api/v1/orgs/{}/service-accounts/{sa_id}/tokens/{}/rotate",
                w.org,
                t["id"].as_str().unwrap()
            ),
            &w.owner,
            json!({}),
        )
        .await
        .json();
    let rot_secret = rot["token"].as_str().unwrap().to_string();
    // A SAML login (its response body must not be logged either) and a rejected one.
    let (rid, cookie) = w.start().await;
    let mut p = P::new("saml-leak@corp.test");
    p.in_response_to = Some(rid);
    let xml = response(&w.key, &p);
    assert_eq!(
        w.post_form("acme", &xml, Some(&cookie)).await.status,
        StatusCode::FOUND
    );
    let _ = w.post_form("acme", &xml, Some(&cookie)).await;
    let _ = Scim {
        w: &w,
        bearer: "scim_wrong-secret-value".into(),
    }
    .get("/Users")
    .await;

    let export = w
        .app
        .get(
            &format!("/api/v1/orgs/{}/audit/export?format=csv", w.org),
            &w.owner,
        )
        .await;
    assert_eq!(export.status, StatusCode::OK);
    let text = export.text();
    let b64_resp = b64(&xml);
    for secret in [&scim, &sa_secret, &rot_secret, &b64_resp] {
        assert!(
            !text.contains(secret.as_str()),
            "secret leaked into the audit log"
        );
    }
    assert!(!text.contains("BEGIN CERTIFICATE"));
    for action in [
        "scim.token.create",
        "scim.user.create",
        "service_account.create",
        "service_account.token.create",
        "service_account.token.rotate",
        "saml.config.put",
        "auth.login.saml",
    ] {
        assert!(
            text.contains(action),
            "missing audit action {action}\n{text}"
        );
    }
    assert!(
        rigel_server::audit::verify(&w.app.st.db, w.org.parse().unwrap())
            .await
            .unwrap()
            .ok
    );
});

// ------------------------------------------------- SSO enforcement and group roles

docker_test!(saml_sessions_under_sso_enforcement, || async {
    let w = world().await;
    let r = w
        .saml_login(
            "alice@corp.test",
            vec![("email".into(), vec!["alice@corp.test".into()])],
        )
        .await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
    let s = w.session_of(&r);
    let org_url = format!("/api/v1/orgs/{}", w.org);
    sqlx::query("UPDATE orgs SET enforce_sso = true")
        .execute(&w.app.st.db)
        .await
        .unwrap();
    // The org's own SAML IdP satisfies enforcement; a password session does not.
    assert_eq!(w.app.get(&org_url, &s).await.status, StatusCode::OK);
    assert_eq!(
        w.app.get(&org_url, &w.owner).await.status,
        StatusCode::FORBIDDEN
    );
    // A token minted from the SAML session inherits it.
    let cs = w.csrf_session(&s).await;
    let t = w
        .app
        .post(
            "/api/v1/tokens",
            &cs,
            json!({"name": "t", "scope": "read", "expires_in_days": 1}),
        )
        .await;
    assert_eq!(t.status, StatusCode::CREATED, "{}", t.text());
    let tok = Auth::Bearer(t.json()["token"].as_str().unwrap().to_string());
    assert_eq!(w.app.get(&org_url, &tok).await.status, StatusCode::OK);

    // The same issuer string minted for a different org's IdP is refused.
    sqlx::query("UPDATE sessions SET oidc_org_id = gen_random_uuid() WHERE auth_method = 'saml'")
        .execute(&w.app.st.db)
        .await
        .unwrap();
    assert_eq!(w.app.get(&org_url, &s).await.status, StatusCode::FORBIDDEN);
    // And so is one whose IdP is no longer the org's configured IdP.
    sqlx::query("UPDATE sessions SET oidc_org_id = $1 WHERE auth_method = 'saml'")
        .bind(w.org.parse::<Uuid>().unwrap())
        .execute(&w.app.st.db)
        .await
        .unwrap();
    assert_eq!(w.app.get(&org_url, &s).await.status, StatusCode::OK);
    sqlx::query("UPDATE org_saml SET idp_entity_id = 'https://other.idp/entity'")
        .execute(&w.app.st.db)
        .await
        .unwrap();
    assert_eq!(w.app.get(&org_url, &s).await.status, StatusCode::FORBIDDEN);
});

docker_test!(
    service_account_tokens_are_exempt_from_sso_but_stay_bound,
    || async {
        let w = world().await;
        let base = format!("/api/v1/orgs/{}/service-accounts", w.org);
        let sa = w
            .app
            .post(&base, &w.owner, json!({"name": "ci"}))
            .await
            .json()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let r = w
            .app
            .post(
                &format!("{base}/{sa}/tokens"),
                &w.owner,
                json!({"name": "r", "scope": "read", "expires_in_days": 7}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        let tok = Auth::Bearer(r.json()["token"].as_str().unwrap().to_string());
        let other = w.app.user("o@globex.test").await;
        let other_org = w.app.create_org(&other, "globex").await;
        sqlx::query("UPDATE orgs SET enforce_sso = true")
            .execute(&w.app.st.db)
            .await
            .unwrap();
        let org_url = format!("/api/v1/orgs/{}", w.org);
        assert_eq!(w.app.get(&org_url, &tok).await.status, StatusCode::OK);
        assert_eq!(
            w.app.get(&org_url, &w.owner).await.status,
            StatusCode::FORBIDDEN
        );
        // Still bound to its org and its scope.
        assert_eq!(
            w.app
                .get(&format!("/api/v1/orgs/{other_org}"), &tok)
                .await
                .status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            w.app
                .post(&format!("{org_url}/workspaces"), &tok, json!({"name": "x"}))
                .await
                .status,
            StatusCode::FORBIDDEN
        );
    }
);

docker_test!(group_granted_roles_apply_per_org, || async {
    let w = world().await;
    w.app.user("v@corp.test").await;
    w.app
        .add_member(&w.owner, &w.org, "v@corp.test", "viewer")
        .await;
    let v = w
        .app
        .login("v@corp.test", "correct-horse-battery")
        .await
        .unwrap();
    let vid: Uuid = w.app.user_id(&v).await.parse().unwrap();
    // The same person is a plain viewer in a second org.
    let other = w.app.user("o@globex.test").await;
    let other_org = w.app.create_org(&other, "globex").await;
    w.app
        .add_member(&other, &other_org, "v@corp.test", "viewer")
        .await;

    let groups = format!("/api/v1/orgs/{}/groups", w.org);
    let g = w
        .app
        .post(&groups, &w.owner, json!({"name": "Ops", "role": "admin"}))
        .await;
    let gid = g.json()["id"].as_str().unwrap().to_string();
    let try_group = |org: String| {
        let (app, v) = (&w.app, &v);
        async move {
            app.post(
                &format!("/api/v1/orgs/{org}/groups"),
                v,
                json!({"name": format!("g{}", Uuid::new_v4().simple())}),
            )
            .await
            .status
        }
    };
    assert_eq!(try_group(w.org.clone()).await, StatusCode::FORBIDDEN);
    let r = w
        .app
        .put(
            &format!("{groups}/{gid}/members/{vid}"),
            &w.owner,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    // The group-granted admin role takes effect in this org only.
    assert_eq!(try_group(w.org.clone()).await, StatusCode::CREATED);
    assert_eq!(try_group(other_org.clone()).await, StatusCode::FORBIDDEN);
    // Removal revokes it.
    let r = w
        .app
        .delete(&format!("{groups}/{gid}/members/{vid}"), &w.owner)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(try_group(w.org.clone()).await, StatusCode::FORBIDDEN);
});
