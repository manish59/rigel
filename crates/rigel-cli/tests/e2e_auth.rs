//! Every authentication scheme end to end against the fixture app, which checks
//! credentials the way a real service would (digest and SigV4 signatures and JWT
//! HMACs are verified, not just looked at), plus inheritance and failure paths.

mod common;

use common::{Coll, request};
use rigel_testkit::fixture::Fixture;

const OK_AUTH: &str = "pm.test('authenticated', () => { pm.response.to.have.status(200); pm.expect(pm.response.json().authenticated).to.equal(true); });";

fn auth_req(c: &Coll, name: &str, path: &str, auth: &str) {
    c.req(name, &request("GET", path, auth, OK_AUTH));
}

#[test]
fn basic_bearer_and_api_key_in_header_and_query() {
    let app = Fixture::start();
    let c = Coll::new();
    auth_req(
        &c,
        "basic",
        "/auth/basic",
        "[auth]\ntype = \"basic\"\nusername = \"admin\"\npassword = \"s3cret\"\n",
    );
    auth_req(
        &c,
        "bearer",
        "/auth/bearer",
        "[auth]\ntype = \"bearer\"\ntoken = \"tkn-123\"\n",
    );
    auth_req(
        &c,
        "api key header",
        "/auth/apikey",
        "[auth]\ntype = \"api_key\"\nkey = \"X-API-Key\"\nvalue = \"k-123\"\nlocation = \"header\"\n",
    );
    auth_req(
        &c,
        "api key query",
        "/auth/apikey",
        "[auth]\ntype = \"api_key\"\nkey = \"api_key\"\nvalue = \"k-123\"\nlocation = \"query\"\n",
    );
    c.run_at(&app.url(), &[]).assert_green();
    let reqs = app.requests();
    assert!(
        reqs[0]
            .header("authorization")
            .unwrap()
            .starts_with("Basic ")
    );
    assert_eq!(reqs[1].header("authorization"), Some("Bearer tkn-123"));
    assert_eq!(reqs[2].header("x-api-key"), Some("k-123"));
    assert!(
        reqs[3].header("x-api-key").is_none(),
        "query placement must not add a header"
    );
    assert_eq!(reqs[3].q("api_key").as_deref(), Some("k-123"));
}

#[test]
fn wrong_credentials_are_rejected_by_the_server_and_reported() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("bad basic", &request("GET", "/auth/basic", "[auth]\ntype = \"basic\"\nusername = \"admin\"\npassword = \"wrong\"\n", "pm.test('rejected with 401', () => pm.response.to.have.status(401));\npm.test('and not authenticated', () => pm.expect(pm.response.json().authenticated).to.equal(undefined));"));
    c.req(
        "bad bearer",
        &request(
            "GET",
            "/auth/bearer",
            "[auth]\ntype = \"bearer\"\ntoken = \"nope\"\n",
            "pm.test('rejected', () => pm.response.to.have.status(401));",
        ),
    );
    c.req(
        "no auth",
        &request(
            "GET",
            "/auth/basic",
            "",
            "pm.test('unauthenticated request gets 401', () => pm.response.to.have.status(401));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn digest_md5_and_sha256_complete_the_challenge_response() {
    let app = Fixture::start();
    let c = Coll::new();
    auth_req(
        &c,
        "digest md5",
        "/auth/digest",
        "[auth]\ntype = \"digest\"\nusername = \"digest-user\"\npassword = \"digest-pass\"\n",
    );
    auth_req(
        &c,
        "digest sha256",
        "/auth/digest-sha256",
        "[auth]\ntype = \"digest\"\nusername = \"digest-user\"\npassword = \"digest-pass\"\n",
    );
    c.req(
        "digest wrong password",
        &request(
            "GET",
            "/auth/digest",
            "[auth]\ntype = \"digest\"\nusername = \"digest-user\"\npassword = \"nope\"\n",
            "pm.test('server refuses', () => pm.response.to.have.status(401));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let md5 = app.requests_to("/auth/digest");
    assert!(
        md5[0].header("authorization").is_none(),
        "first attempt is anonymous"
    );
    let h = md5[1].header("authorization").unwrap();
    assert!(
        h.starts_with("Digest ") && h.contains("qop=auth") && h.contains("nc=00000001"),
        "{h}"
    );
    assert!(
        app.requests_to("/auth/digest-sha256")[1]
            .header("authorization")
            .unwrap()
            .contains("algorithm=SHA-256")
    );
}

#[test]
fn oauth2_client_credentials_with_basic_header_and_with_body() {
    let app = Fixture::start();
    let c = Coll::new();
    let token_url = format!("{}/oauth/token", app.url());
    auth_req(
        &c,
        "oauth basic header",
        "/auth/oauth2",
        &format!(
            "[auth]\ntype = \"oauth2\"\ngrant = \"client_credentials\"\ntoken_url = \"{token_url}\"\nclient_id = \"cid\"\nclient_secret = \"csecret\"\nscope = \"read write\"\naudience = \"https://api.test\"\nclient_auth = \"basic_header\"\n"
        ),
    );
    auth_req(
        &c,
        "oauth body creds",
        "/auth/oauth2",
        &format!(
            "[auth]\ntype = \"oauth2\"\ngrant = \"client_credentials\"\ntoken_url = \"{token_url}\"\nclient_id = \"cid\"\nclient_secret = \"csecret\"\nclient_auth = \"body\"\n"
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let tokens = app.requests_to("/oauth/token");
    assert_eq!(tokens.len(), 2);
    assert!(
        tokens[0]
            .header("authorization")
            .unwrap()
            .starts_with("Basic ")
    );
    let form0 = tokens[0].text();
    assert!(
        form0.contains("grant_type=client_credentials") && form0.contains("scope=read+write")
            || form0.contains("scope=read%20write"),
        "{form0}"
    );
    assert!(form0.contains("audience="), "{form0}");
    assert!(
        tokens[1].header("authorization").is_none(),
        "body auth must not send a Basic header"
    );
    assert!(
        tokens[1].text().contains("client_id=cid")
            && tokens[1].text().contains("client_secret=csecret")
    );
    let used = app.requests_to("/auth/oauth2");
    assert!(
        used[0]
            .header("authorization")
            .unwrap()
            .starts_with("Bearer at-client_credentials-")
    );
}

#[test]
fn oauth2_token_is_cached_between_requests_in_a_run() {
    let app = Fixture::start();
    let c = Coll::new();
    let auth = format!(
        "[auth]\ntype = \"oauth2\"\ngrant = \"client_credentials\"\ntoken_url = \"{}/oauth/token\"\nclient_id = \"cid\"\nclient_secret = \"csecret\"\n",
        app.url()
    );
    for i in 0..3 {
        auth_req(&c, &format!("call {i}"), "/auth/oauth2", &auth);
    }
    c.run_at(&app.url(), &[]).assert_green();
    assert_eq!(
        app.requests_to("/oauth/token").len(),
        1,
        "one token fetch serves all three calls"
    );
    let toks: Vec<String> = app
        .requests_to("/auth/oauth2")
        .iter()
        .map(|r| r.header("authorization").unwrap().to_owned())
        .collect();
    assert!(toks.iter().all(|t| *t == toks[0]));
}

#[test]
fn oauth2_password_and_refresh_token_grants() {
    let app = Fixture::start();
    let c = Coll::new();
    let url = format!("{}/oauth/token", app.url());
    auth_req(
        &c,
        "password grant",
        "/auth/oauth2",
        &format!(
            "[auth]\ntype = \"oauth2\"\ngrant = \"password\"\ntoken_url = \"{url}\"\nclient_id = \"cid\"\nclient_secret = \"csecret\"\nusername = \"ada\"\npassword = \"lovelace\"\n"
        ),
    );
    auth_req(
        &c,
        "refresh grant",
        "/auth/oauth2",
        &format!(
            "[auth]\ntype = \"oauth2\"\ngrant = \"authorization_code\"\ntoken_url = \"{url}\"\nauth_url = \"{}/authorize\"\nclient_id = \"cid\"\nclient_secret = \"csecret\"\nrefresh_token = \"rt-1\"\n",
            app.url()
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let t = app.requests_to("/oauth/token");
    assert!(t[0].text().contains("grant_type=password") && t[0].text().contains("username=ada"));
    assert!(
        t[1].text().contains("grant_type=refresh_token")
            && t[1].text().contains("refresh_token=rt-1"),
        "refresh token is used non-interactively: {}",
        t[1].text()
    );
}

#[test]
fn oauth2_with_bad_client_secret_fails_the_request() {
    let app = Fixture::start();
    let c = Coll::new();
    auth_req(
        &c,
        "bad secret",
        "/auth/oauth2",
        &format!(
            "[auth]\ntype = \"oauth2\"\ngrant = \"client_credentials\"\ntoken_url = \"{}/oauth/token\"\nclient_id = \"cid\"\nclient_secret = \"WRONG\"\n",
            app.url()
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    assert_ne!(run.code(), 0, "{}", run.text());
    assert!(
        app.requests_to("/auth/oauth2").is_empty()
            || app.requests_to("/auth/oauth2")[0]
                .header("authorization")
                .is_none_or(|h| !h.starts_with("Bearer at-"))
    );
}

#[test]
fn aws_sigv4_signatures_verify_for_get_post_query_and_session_token() {
    let app = Fixture::start();
    let c = Coll::new();
    let creds =
        "access_key = \"AKIDEXAMPLE\"\nsecret_key = \"wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY\"\n";
    let check = "pm.test('signature verified by the server', () => { pm.response.to.have.status(200); const j = pm.response.json(); pm.expect(j.authenticated).to.equal(true); });";
    c.req("sigv4 get", &request("GET", "/auth/sigv4?b=2&a=1&a=0", &format!("[auth]\ntype = \"aws_sigv4\"\n{creds}region = \"us-east-1\"\nservice = \"execute-api\"\n"), check));
    c.req("sigv4 post body", &request("POST", "/auth/sigv4", &format!("[auth]\ntype = \"aws_sigv4\"\n{creds}region = \"eu-west-2\"\nservice = \"s3\"\n[body]\ntype = \"json\"\ntext = '{{\"k\": \"v\"}}'\n"), "pm.test('region and service in scope', () => { const j = pm.response.json(); pm.expect(j.region).to.equal('eu-west-2'); pm.expect(j.service).to.equal('s3'); });"));
    c.req("sigv4 session token", &request("GET", "/auth/sigv4", &format!("[auth]\ntype = \"aws_sigv4\"\n{creds}region = \"us-east-1\"\nservice = \"sts\"\nsession_token = \"FQoGZXIvYXdzEXAMPLE\"\n"), check));
    c.req("sigv4 bad secret", &request("GET", "/auth/sigv4", "[auth]\ntype = \"aws_sigv4\"\naccess_key = \"AKIDEXAMPLE\"\nsecret_key = \"wrong\"\nregion = \"us-east-1\"\nservice = \"s3\"\n", "pm.test('server rejects a wrong secret', () => pm.response.to.have.status(403));"));
    c.run_at(&app.url(), &[]).assert_green();
    let reqs = app.requests();
    assert!(
        reqs[0]
            .header("authorization")
            .unwrap()
            .starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/")
    );
    assert!(reqs[0].header("x-amz-date").is_some());
    assert_eq!(
        reqs[2].header("x-amz-security-token"),
        Some("FQoGZXIvYXdzEXAMPLE")
    );
}

#[test]
fn jwt_auth_signs_hs256_hs384_hs512_tokens_the_server_can_verify() {
    let app = Fixture::start();
    let c = Coll::new();
    for alg in ["HS256", "HS384", "HS512"] {
        c.req(
            &format!("jwt {alg}"),
            &request(
                "GET",
                "/auth/jwt",
                &format!("[auth]\ntype = \"jwt\"\nalgorithm = \"{alg}\"\nsecret = \"jwt-secret\"\npayload = '{{\"sub\": \"42\", \"role\": \"admin\"}}'\n"),
                &format!("const j = pm.response.json(); pm.test('{alg} verified', () => {{ pm.expect(j.authenticated).to.equal(true); pm.expect(j.header.alg).to.equal('{alg}'); pm.expect(j.claims.sub).to.equal('42'); pm.expect(j.claims.role).to.equal('admin'); }});"),
            ),
        );
    }
    c.req(
        "jwt wrong secret",
        &request(
            "GET",
            "/auth/jwt",
            "[auth]\ntype = \"jwt\"\nalgorithm = \"HS256\"\nsecret = \"nope\"\npayload = '{}'\n",
            "pm.test('bad signature rejected', () => pm.response.to.have.status(401));",
        ),
    );
    c.req("jwt in query", &request("GET", "/auth/jwt", "[auth]\ntype = \"jwt\"\nalgorithm = \"HS256\"\nsecret = \"jwt-secret\"\npayload = '{\"sub\": \"q\"}'\nlocation = \"query\"\nquery_param = \"token\"\n", "pm.test('token accepted from the query', () => pm.expect(pm.response.json().claims.sub).to.equal('q'));"));
    c.run_at(&app.url(), &[]).assert_green();
    assert!(app.requests().last().unwrap().q("token").is_some());
}

#[test]
fn other_schemes_put_a_well_formed_header_on_the_wire() {
    let app = Fixture::start();
    let c = Coll::new();
    let h = "pm.test('header present', () => pm.expect(pm.response.json().authorization).to.be.a('string'));";
    c.req("hawk", &request("GET", "/auth/echo", "[auth]\ntype = \"hawk\"\nid = \"dh37fgj492je\"\nkey = \"werxhqb98rpaxn39848xrunpaw3489ruxnpa98w4rxn\"\nalgorithm = \"sha256\"\n", h));
    c.req("oauth1 header", &request("GET", "/auth/echo", "[auth]\ntype = \"oauth1\"\nsignature_method = \"HMAC-SHA1\"\nconsumer_key = \"ck\"\nconsumer_secret = \"cs\"\ntoken = \"t\"\ntoken_secret = \"ts\"\n", h));
    c.req("oauth1 query", &request("GET", "/auth/echo", "[auth]\ntype = \"oauth1\"\nsignature_method = \"HMAC-SHA256\"\nconsumer_key = \"ck\"\nconsumer_secret = \"cs\"\nplacement = \"query\"\n", "pm.test('no Authorization header, signature in the query', () => pm.expect(pm.response.json().authorization).to.equal(null));"));
    c.req("akamai", &request("GET", "/auth/echo", "[auth]\ntype = \"akamai_edgegrid\"\naccess_token = \"at\"\nclient_token = \"ct\"\nclient_secret = \"cs\"\n", h));
    let key = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rigel-queues/tests/test_rsa_key.pem"
    ))
    .unwrap();
    c.req("asap", &request("GET", "/auth/echo", &format!("[auth]\ntype = \"asap\"\nissuer = \"issuer\"\naudience = \"aud\"\nkey_id = \"kid/1\"\nprivate_key = '''{key}'''\n"), h));
    c.run_at(&app.url(), &[]).assert_green();
    let r = app.requests();
    assert!(
        r[0].header("authorization")
            .unwrap()
            .starts_with("Hawk id=\"dh37fgj492je\"")
    );
    let o1 = r[1].header("authorization").unwrap();
    assert!(
        o1.starts_with("OAuth ")
            && o1.contains("oauth_signature_method=\"HMAC-SHA1\"")
            && o1.contains("oauth_consumer_key=\"ck\"")
            && o1.contains("oauth_signature="),
        "{o1}"
    );
    assert!(
        r[2].header("authorization").is_none() && r[2].query.contains("oauth_signature="),
        "query placement: {}",
        r[2].target
    );
    assert!(
        r[2].query.contains("oauth_signature_method=HMAC-SHA256"),
        "{}",
        r[2].target
    );
    assert!(
        r[3].header("authorization")
            .unwrap()
            .starts_with("EG1-HMAC-SHA256 client_token=ct;access_token=at;")
    );
    assert!(
        r[4].header("authorization")
            .unwrap()
            .starts_with("Bearer ey")
    );
}

#[test]
fn ntlm_starts_the_handshake_with_a_negotiate_message() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req("ntlm", &request("GET", "/auth/ntlm", "[auth]\ntype = \"ntlm\"\nusername = \"u\"\npassword = \"p\"\ndomain = \"D\"\n", "pm.test('server answered', () => pm.expect(pm.response.code).to.be.oneOf([200, 401]));"));
    c.run_at(&app.url(), &[]).assert_green();
    let r = app.requests_to("/auth/ntlm");
    let negotiate = r[0]
        .header("authorization")
        .expect("Rigel sends the Type 1 message pre-emptively");
    assert!(
        negotiate.starts_with("NTLM TlRMTVNTUAAB"),
        "Type 1 message (NTLMSSP\\0\\1): {negotiate}"
    );
}

#[test]
fn auth_inherits_folder_to_collection_and_can_be_overridden_or_removed() {
    let app = Fixture::start();
    let c = Coll::with_meta("\n[auth]\ntype = \"bearer\"\ntoken = \"coll-token\"\n");
    c.folder("api", "name = \"api\"\nseq = 1\n[auth]\ntype = \"basic\"\nusername = \"admin\"\npassword = \"s3cret\"\n");
    c.folder("plain", "name = \"plain\"\nseq = 2\n");
    c.req_in(
        "api",
        "inherits folder basic",
        &request("GET", "/auth/basic", "", OK_AUTH),
    );
    c.req_in(
        "api",
        "overrides with bearer",
        &request(
            "GET",
            "/auth/bearer",
            "[auth]\ntype = \"bearer\"\ntoken = \"tkn-123\"\n",
            OK_AUTH,
        ),
    );
    c.req_in("api", "removes auth", &request("GET", "/echo", "[auth]\ntype = \"none\"\n", "pm.test('no authorization header', () => pm.expect(pm.response.json().headers.authorization).to.equal(undefined));"));
    c.req_in("plain", "inherits collection bearer", &request("GET", "/echo", "", "pm.test('collection token used', () => pm.expect(pm.response.json().headers.authorization).to.equal('Bearer coll-token'));"));
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn auth_values_use_variables_and_secret_refs_from_the_environment() {
    let app = Fixture::start();
    let c = Coll::new();
    c.file("environments/ci.toml", "name = \"ci\"\n[[variables]]\nkey = \"user\"\nvalue = \"admin\"\n[[variables]]\nkey = \"pw\"\nvalue = \"env://E2E_BASIC_PASSWORD\"\nsecret = true\n");
    auth_req(
        &c,
        "basic from vars",
        "/auth/basic",
        "[auth]\ntype = \"basic\"\nusername = \"{{user}}\"\npassword = \"{{pw}}\"\n",
    );
    let run = c.run_with(
        &["--env-var", &format!("base={}", app.url()), "-e", "ci"],
        &[("E2E_BASIC_PASSWORD", "s3cret")],
    );
    run.assert_green();
    assert!(
        !run.text().contains("s3cret"),
        "secrets must not be printed"
    );
    assert!(
        !std::fs::read_to_string(&run.report_path)
            .unwrap()
            .contains("s3cret"),
        "secrets must not be written to the report"
    );
}
