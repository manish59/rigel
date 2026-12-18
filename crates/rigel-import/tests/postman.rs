use rigel_import::postman::PostmanImporter;
use rigel_import::{ImportError, Importer};
use rigel_model::*;

const V21: &str = include_str!("fixtures/postman/v21.json");
const V20: &str = include_str!("fixtures/postman/v20.json");

fn req(c: &Collection, name: &str) -> Request {
    c.flatten()
        .into_iter()
        .find(|(_, r)| r.request.name == name)
        .unwrap_or_else(|| panic!("no request {name}"))
        .1
        .request
        .clone()
}

fn folder<'a>(f: &'a Folder, name: &str) -> &'a Folder {
    f.items
        .iter()
        .find_map(|i| match i {
            Item::Folder(f) if f.name == name => Some(f),
            _ => None,
        })
        .unwrap()
}

fn script(code: &str) -> Option<Script> {
    Some(Script {
        lang: ScriptLang::Js,
        code: code.into(),
    })
}

#[test]
fn v21_collection_level() {
    let imp = PostmanImporter.import(V21).unwrap();
    let c = &imp.collection;
    assert_eq!(c.meta.name, "Shop API");
    assert_eq!(c.meta.description.as_deref(), Some("Demo shop collection"));
    let vars: Vec<_> = imp
        .variables
        .iter()
        .map(|v| (v.key.as_str(), v.value.as_str(), v.enabled))
        .collect();
    assert_eq!(
        vars,
        [
            ("baseUrl", "https://api.example.com", true),
            ("retries", "3", true),
            ("legacy", "x", false)
        ]
    );
    let bearer = Auth::Bearer {
        token: "{{token}}".into(),
    };
    assert_eq!(c.meta.auth, bearer);
    assert_eq!(c.root.auth, bearer);
    assert_eq!(
        c.meta.scripts.pre_request,
        script("console.log('root');\npm.variables.set('a', 1);")
    );
    assert_eq!(c.meta.scripts.tests, script("pm.test('root', () => {});"));
    assert_eq!(c.root.scripts, c.meta.scripts);
    assert_eq!(c.root.name, "Shop API");
    assert_eq!(c.root.items.len(), 6);

    // saved examples are imported, not dropped
    assert!(
        !imp.warnings
            .iter()
            .any(|w| w.contains("saved response example"))
    );
    let total: usize = c
        .flatten()
        .iter()
        .map(|(_, r)| r.request.examples.len())
        .sum();
    assert_eq!(total, 2);
}

#[test]
fn postman_examples_import() {
    let src = r#"{"info":{"name":"X","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "item":[{"name":"Get","request":{"method":"GET","url":"http://h/u?a=1"},
        "response":[{"name":"found","originalRequest":{"method":"GET","url":{"raw":"http://h/u?a=1"}},
          "code":404,"header":[{"key":"Content-Type","value":"application/json"}],"body":"{\"e\":1}"}]}]}"#;
    let c = PostmanImporter.import(src).unwrap().collection;
    let r = req(&c, "Get");
    assert_eq!(r.examples.len(), 1);
    let e = &r.examples[0];
    assert_eq!((e.name.as_str(), e.status), ("found", 404));
    assert_eq!(e.body, "{\"e\":1}");
    assert_eq!(e.content_type.as_deref(), Some("application/json"));
    assert_eq!(e.request_snapshot.as_ref().unwrap().method, "GET");
}

#[test]
fn v21_folders_and_requests() {
    let c = PostmanImporter.import(V21).unwrap().collection;
    let users = folder(&c.root, "Users");
    assert_eq!(users.seq, 1);
    assert_eq!(
        users.auth,
        Auth::Basic {
            username: "admin".into(),
            password: "{{pw}}".into()
        }
    );
    assert_eq!(users.scripts.pre_request, script("// folder pre"));
    let nested = folder(users, "Nested");
    assert_eq!(nested.seq, 3);

    let list = req(&c, "List users");
    assert_eq!(list.method, "GET");
    assert_eq!(list.url, "{{baseUrl}}/users");
    assert_eq!(list.seq, 1);
    assert_eq!(list.docs.as_deref(), Some("Lists users"));
    assert_eq!(
        list.params,
        vec![
            KeyValue::new("page", "1"),
            KeyValue {
                description: Some("page size".into()),
                ..KeyValue::new("per_page", "20")
            },
            KeyValue {
                enabled: false,
                ..KeyValue::new("sort", "name")
            },
        ]
    );
    assert_eq!(
        list.headers,
        vec![
            KeyValue::new("Accept", "application/json"),
            KeyValue {
                enabled: false,
                description: Some("debug only".into()),
                ..KeyValue::new("X-Debug", "1")
            }
        ]
    );
    assert_eq!(list.auth, Auth::Inherit);
    assert!(list.scripts.pre_request.is_none());
    assert_eq!(
        list.scripts.tests,
        script("pm.test('200', () => pm.response.to.have.status(200));")
    );

    let create = req(&c, "Create user");
    assert_eq!(create.method, "POST");
    assert_eq!(create.url, "{{baseUrl}}/users");
    assert_eq!(
        create.body,
        Body::Json {
            text: "{\"name\": \"Ada\"}".into()
        }
    );
    assert_eq!(create.auth, Auth::None);
    assert!(!create.settings.follow_redirects);
    assert!(!create.settings.verify_tls);

    let deep = req(&c, "Deep request");
    assert_eq!(deep.method, "PUT");
    assert_eq!(deep.url, "https://api.example.com:8443/v1/deep");
    assert_eq!(deep.auth, Auth::Inherit);
    assert_eq!(
        deep.body,
        Body::FormUrlencoded {
            fields: vec![
                KeyValue::new("a", "1"),
                KeyValue {
                    enabled: false,
                    ..KeyValue::new("b", "2")
                }
            ]
        }
    );

    let ping = req(&c, "Ping");
    assert_eq!(ping.method, "GET");
    assert_eq!(ping.url, "https://plain.test/ping");
    assert_eq!(
        ping.params,
        vec![KeyValue::new("x", "1"), KeyValue::new("y", "")]
    );
}

#[test]
fn v21_bodies() {
    let c = PostmanImporter.import(V21).unwrap().collection;
    let raw = |text: &str, ct: Option<&str>| Body::Raw {
        text: text.into(),
        content_type: ct.map(Into::into),
    };
    assert_eq!(
        req(&c, "Raw XML").body,
        raw("<a/>", Some("application/xml"))
    );
    assert_eq!(req(&c, "Raw HTML").body, raw("<p/>", Some("text/html")));
    assert_eq!(
        req(&c, "Raw JS").body,
        raw("1+1", Some("application/javascript"))
    );
    assert_eq!(req(&c, "Raw text").body, raw("hello", Some("text/plain")));
    assert_eq!(req(&c, "Raw plain").body, raw("bare", None));
    assert_eq!(
        req(&c, "Multipart").body,
        Body::Multipart {
            parts: vec![
                MultipartPart {
                    key: "title".into(),
                    value: "Hi".into(),
                    file: None,
                    enabled: true,
                    ..MultipartPart::text("", "")
                },
                MultipartPart {
                    key: "avatar".into(),
                    value: String::new(),
                    file: Some("files/a.png".into()),
                    enabled: true,
                    ..MultipartPart::text("", "")
                },
                MultipartPart {
                    key: "docs".into(),
                    value: String::new(),
                    file: Some("files/1.pdf".into()),
                    enabled: true,
                    more_files: vec!["files/2.pdf".into()],
                    ..MultipartPart::text("", "")
                },
                MultipartPart {
                    key: "off".into(),
                    value: "x".into(),
                    file: None,
                    enabled: false,
                    ..MultipartPart::text("", "")
                },
            ]
        }
    );
    assert_eq!(
        req(&c, "GraphQL").body,
        Body::Graphql {
            query: "{ me { id } }".into(),
            variables: Some("{\"a\":1}".into())
        }
    );
    assert_eq!(
        req(&c, "Binary").body,
        Body::Binary {
            path: "files/blob.bin".into(),
            content_type: None,
        }
    );
    assert_eq!(req(&c, "Disabled body").body, Body::None);
}

#[test]
fn v21_auth_and_warnings() {
    let imp = PostmanImporter.import(V21).unwrap();
    let c = &imp.collection;
    assert_eq!(
        req(c, "Api key").auth,
        Auth::ApiKey {
            key: "X-Key".into(),
            value: "{{k}}".into(),
            location: ApiKeyLocation::Query
        }
    );
    assert_eq!(
        req(c, "Digest").auth,
        Auth::Digest(DigestAuth {
            username: "u".into(),
            password: "p".into()
        })
    );
    assert_eq!(
        req(c, "OAuth2 client credentials").auth,
        Auth::OAuth2(Box::new(OAuth2Auth {
            grant: OAuth2Grant::ClientCredentials,
            token_url: "https://auth.test/token".into(),
            client_id: "cid".into(),
            client_secret: "{{secret}}".into(),
            scope: Some("read write".into()),
            audience: Some("api".into()),
            username: None,
            password: None,
            client_auth: OAuth2ClientAuth::Body,
            ..Default::default()
        }))
    );
    assert_eq!(
        req(c, "OAuth2 password").auth,
        Auth::OAuth2(Box::new(OAuth2Auth {
            grant: OAuth2Grant::Password,
            token_url: "https://auth.test/token".into(),
            client_id: "cid".into(),
            client_secret: String::new(),
            scope: None,
            audience: None,
            username: Some("bob".into()),
            password: Some("hunter2".into()),
            client_auth: OAuth2ClientAuth::BasicHeader,
            ..Default::default()
        }))
    );
    assert_eq!(req(c, "OAuth2 code").auth, Auth::None);
    assert_eq!(
        req(c, "AWS").auth,
        Auth::AwsSigV4(AwsSigV4Auth {
            access_key: "AK".into(),
            secret_key: "SK".into(),
            region: "us-east-1".into(),
            service: "s3".into(),
            session_token: Some("tok".into())
        })
    );
    assert_eq!(
        req(c, "JWT HS512").auth,
        Auth::Jwt(JwtAuth {
            algorithm: JwtAlgorithm::HS512,
            secret: "s3".into(),
            payload: "{\"sub\":\"1\"}".into(),
            header_prefix: Some("Bearer".into()),
            location: ApiKeyLocation::Query,
            query_param: Some("jwt".into()),
            ..Default::default()
        })
    );
    assert_eq!(req(c, "JWT RS256").auth, Auth::None);
    assert_eq!(req(c, "Kerberos").auth, Auth::None);
    assert_eq!(
        req(c, "Bearer").auth,
        Auth::Bearer {
            token: "abc".into()
        }
    );

    let has = |needle: &str| imp.warnings.iter().any(|w| w.contains(needle));
    assert!(has("OAuth2 code") && has("custom_grant"));
    assert!(has("JWT RS256") && has("EdDSA"));
    assert!(has("Kerberos") && has("kerberos"));
    assert!(has("folder \"Users\"") && has("description"));
}

#[test]
fn v20_object_style_auth() {
    let imp = PostmanImporter.import(V20).unwrap();
    let c = &imp.collection;
    assert_eq!(c.meta.name, "Legacy API");
    assert_eq!(c.meta.description.as_deref(), Some("Old school"));
    let basic = Auth::Basic {
        username: "root".into(),
        password: "toor".into(),
    };
    assert_eq!(c.meta.auth, basic);
    assert_eq!(c.root.auth, basic);
    let f = folder(&c.root, "Legacy folder");
    assert_eq!(
        f.auth,
        Auth::ApiKey {
            key: "X-Api".into(),
            value: "v".into(),
            location: ApiKeyLocation::Header
        }
    );
    let token = req(c, "Token");
    assert_eq!(token.method, "POST");
    assert_eq!(
        token.auth,
        Auth::OAuth2(Box::new(OAuth2Auth {
            grant: OAuth2Grant::ClientCredentials,
            token_url: "https://legacy.test/oauth".into(),
            client_id: "id".into(),
            client_secret: "sec".into(),
            scope: Some("all".into()),
            ..Default::default()
        }))
    );
    assert_eq!(
        token.body,
        Body::Raw {
            text: "{}".into(),
            content_type: None
        }
    );
    assert_eq!(
        req(c, "Signed").auth,
        Auth::AwsSigV4(AwsSigV4Auth {
            access_key: "A".into(),
            secret_key: "S".into(),
            region: "eu-west-1".into(),
            service: "execute-api".into(),
            session_token: None
        })
    );
    assert!(imp.warnings.is_empty());
}

#[test]
fn round_trip_through_disk() {
    let imported = PostmanImporter.import(V21).unwrap().collection;
    let dir = tempfile::tempdir().unwrap();
    rigel_model::project::save_collection_in_project(dir.path(), &imported).unwrap();
    let loaded = fs::load_collection(dir.path()).unwrap();

    assert_eq!(loaded.meta, imported.meta);
    let before = imported.flatten();
    let after = loaded.flatten();
    assert_eq!(before.len(), after.len());
    for ((_, a), (_, b)) in before.iter().zip(after.iter()) {
        assert_eq!(a.request.name, b.request.name);
        assert_eq!(a.request.method, b.request.method);
        assert_eq!(a.request.url, b.request.url);
        assert_eq!(a.request.body, b.request.body);
        assert_eq!(a.request.auth, b.request.auth);
    }
}

#[test]
fn invalid_inputs() {
    for input in [
        "not json {",
        "[1, 2]",
        "{\"foo\": 1}",
        "{\"info\": {\"name\": \"x\"}}",
    ] {
        let err = PostmanImporter.import(input).unwrap_err();
        assert!(
            matches!(
                err,
                ImportError::Invalid {
                    format: "postman",
                    ..
                }
            ),
            "{input}: {err:?}"
        );
    }
}

#[test]
fn auto_detect() {
    let imp = rigel_import::import(V21, None).unwrap();
    assert_eq!(imp.collection.meta.name, "Shop API");
    let imp = rigel_import::import(V20, None).unwrap();
    assert_eq!(imp.collection.meta.name, "Legacy API");
}

#[test]
fn fragments_dropped_with_warning() {
    let imp = PostmanImporter.import(V21).unwrap();
    let frag = req(&imp.collection, "Fragment");
    assert_eq!(frag.url, "http://x.test/p");
    assert_eq!(frag.params, vec![KeyValue::new("a", "1")]);
    let only = req(&imp.collection, "Fragment only");
    assert_eq!(only.url, "http://x.test/q");
    assert!(only.params.is_empty());
    let has = |n: &str| imp.warnings.iter().any(|w| w == n);
    assert!(has("request \"Fragment\": URL fragment \"#sec\" dropped"));
    assert!(has(
        "request \"Fragment only\": URL fragment \"#top\" dropped"
    ));
}

#[test]
fn jwt_base64_secret_warns() {
    let imp = PostmanImporter.import(V21).unwrap();
    assert!(
        imp.warnings
            .iter()
            .any(|w| w.contains("request \"JWT HS512\"")
                && w.contains("JWT secret is base64-encoded in Postman"))
    );
    // the secret is kept as-is
    assert!(matches!(req(&imp.collection, "JWT HS512").auth, Auth::Jwt(j) if j.secret == "s3"));
}

const AUTH_ALL: &str = include_str!("fixtures/postman/auth_all.json");

fn auth_of(imp: &rigel_import::Imported, name: &str) -> Auth {
    req(&imp.collection, name).auth
}

#[test]
fn every_auth_type_maps() {
    let imp = PostmanImporter.import(AUTH_ALL).unwrap();

    assert_eq!(
        auth_of(&imp, "OAuth1"),
        Auth::OAuth1(OAuth1Auth {
            signature_method: OAuth1SignatureMethod::HmacSha256,
            consumer_key: "ck".into(),
            consumer_secret: "cs".into(),
            token: "t".into(),
            token_secret: "ts".into(),
            realm: Some("r".into()),
            callback: Some("http://cb".into()),
            verifier: Some("v".into()),
            timestamp: Some("1700000000".into()),
            nonce: Some("abc".into()),
            placement: OAuth1Placement::Header,
            include_body_hash: true,
        })
    );
    assert!(matches!(auth_of(&imp, "OAuth1 body"),
        Auth::OAuth1(o) if o.signature_method == OAuth1SignatureMethod::Plaintext
            && o.placement == OAuth1Placement::Query));
    assert_eq!(auth_of(&imp, "OAuth1 bad"), Auth::None);

    assert_eq!(
        auth_of(&imp, "Hawk"),
        Auth::Hawk(HawkAuth {
            id: "id".into(),
            key: "key".into(),
            algorithm: HawkAlgorithm::Sha1,
            user: Some("u".into()),
            ext: Some("x".into()),
            app: Some("a".into()),
            dlg: Some("d".into()),
            nonce: Some("n".into()),
            timestamp: Some("123".into()),
            include_payload_hash: true,
        })
    );
    assert_eq!(
        auth_of(&imp, "NTLM"),
        Auth::Ntlm(NtlmAuth {
            username: "bob".into(),
            password: "pw".into(),
            domain: "CORP".into(),
            workstation: "WS1".into(),
        })
    );
    assert_eq!(
        auth_of(&imp, "Edgegrid"),
        Auth::Akamai(AkamaiAuth {
            access_token: "at".into(),
            client_token: "ct".into(),
            client_secret: "cs".into(),
            headers_to_sign: vec!["x-a".into(), "x-b".into()],
            max_body: None,
            nonce: Some("n".into()),
            timestamp: Some("20240101T00:00:00+0000".into()),
        })
    );
    assert_eq!(
        auth_of(&imp, "ASAP"),
        Auth::Asap(AsapAuth {
            algorithm: JwtAlgorithm::ES256,
            issuer: "iss".into(),
            audience: "aud".into(),
            key_id: "k1".into(),
            private_key: "PEM".into(),
            subject: Some("sub".into()),
            claims: "{\"x\":1}".into(),
            expiry_secs: Some(600),
        })
    );
    assert!(matches!(auth_of(&imp, "JWT PS384"),
        Auth::Jwt(j) if j.algorithm == JwtAlgorithm::PS384 && j.secret == "PEM"
            && j.header == "{\"kid\":\"k\"}"));

    assert_eq!(
        auth_of(&imp, "OAuth2 code"),
        Auth::OAuth2(Box::new(OAuth2Auth {
            grant: OAuth2Grant::AuthorizationCode,
            token_url: "https://a.test/token".into(),
            client_id: "cid".into(),
            auth_url: Some("https://a.test/auth".into()),
            redirect_uri: Some("http://127.0.0.1:8080/cb".into()),
            refresh_token: Some("rt".into()),
            extra_params: vec![KeyValue {
                key: "prompt".into(),
                value: "consent".into(),
                enabled: true,
                description: None,
            }],
            disable_pkce: true,
            ..Default::default()
        }))
    );
    assert!(matches!(auth_of(&imp, "OAuth2 pkce"),
        Auth::OAuth2(o) if o.grant == OAuth2Grant::AuthorizationCode && !o.disable_pkce
            && o.auth_url.as_deref() == Some("https://a.test/auth")));
    assert!(matches!(auth_of(&imp, "OAuth2 implicit"),
        Auth::OAuth2(o) if o.grant == OAuth2Grant::Implicit && o.auth_url.is_some()));
    assert!(matches!(auth_of(&imp, "OAuth2 device"),
        Auth::OAuth2(o) if o.grant == OAuth2Grant::DeviceCode && o.auth_url.is_none()
            && o.device_auth_url.as_deref() == Some("https://a.test/device")));
}

#[test]
fn auth_import_warnings_are_not_silent() {
    let imp = PostmanImporter.import(AUTH_ALL).unwrap();
    let has = |label: &str, needle: &str| {
        imp.warnings
            .iter()
            .any(|w| w.contains(label) && w.contains(needle))
    };
    assert!(has("request \"OAuth1\"", "addEmptyParamsToSign"));
    assert!(has("request \"OAuth1 body\"", "query parameters"));
    assert!(has("request \"OAuth1 bad\"", "MD5"));
    assert!(has("request \"NTLM\"", "disableRetryRequest"));
    assert!(has("request \"Edgegrid\"", "baseURL"));
    assert!(has("request \"OAuth2 code\"", "refreshTokenUrl"));
    assert!(has("request \"OAuth2 code\"", "\"login_hint\""));
    assert!(has("request \"OAuth2 code\"", "\"resource\""));
    assert!(has("request \"OAuth2 code\"", "headerPrefix \"Token\""));
    assert!(has("request \"OAuth2 code\"", "addTokenTo=queryParams"));
    assert!(has("request \"OAuth2 code\"", "\"weirdKey\""));
    assert!(!has("request \"OAuth2 code\"", "tokenName"));
    // fully mappable types stay quiet
    for quiet in ["\"Hawk\"", "\"ASAP\"", "\"JWT PS384\"", "\"OAuth2 pkce\""] {
        assert!(
            !imp.warnings.iter().any(|w| w.contains(quiet)),
            "unexpected warning for {quiet}"
        );
    }
}

#[test]
fn path_variables_are_imported() {
    let json = r#"{
      "info": {"name": "PV", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "item": [{"name": "Get user", "request": {"method": "GET", "url": {
        "raw": "{{base}}/users/:id/orgs/:org",
        "host": ["{{base}}"], "path": ["users", ":id", "orgs", ":org"],
        "variable": [{"key": "id", "value": "42"}, {"key": "org", "value": "acme", "disabled": true}]
      }}}]
    }"#;
    let imp = rigel_import::import(json, None).unwrap();
    let Item::Request(r) = &imp.collection.root.items[0] else {
        panic!("not a request")
    };
    assert_eq!(r.request.url, "{{base}}/users/:id/orgs/:org");
    assert_eq!(r.request.path_vars.len(), 2);
    assert_eq!(
        (
            r.request.path_vars[0].key.as_str(),
            r.request.path_vars[0].value.as_str()
        ),
        ("id", "42")
    );
    assert!(!r.request.path_vars[1].enabled);
}

#[test]
fn formdata_content_type_description_and_many_files() {
    let json = r#"{"info":{"name":"X","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "item":[{"name":"Up","request":{"method":"POST","url":"http://h/u","body":{"mode":"formdata","formdata":[
        {"key":"meta","type":"text","value":"{}","contentType":"application/json","description":"the meta"},
        {"key":"docs","type":"file","src":["a.pdf","b.pdf","c.pdf"],"disabled":true}]}}}]}"#;
    let c = PostmanImporter.import(json).unwrap().collection;
    let Body::Multipart { parts } = req(&c, "Up").body else {
        panic!()
    };
    assert_eq!(parts[0].content_type.as_deref(), Some("application/json"));
    assert_eq!(parts[0].description.as_deref(), Some("the meta"));
    assert_eq!(parts[1].file.as_deref(), Some("a.pdf"));
    assert_eq!(parts[1].more_files, ["b.pdf", "c.pdf"]);
    assert!(!parts[1].enabled);
}
