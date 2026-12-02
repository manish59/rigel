//! `pm.response.soap()` over SOAP 1.1 and 1.2 envelopes.

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptOutput, ScriptRequest,
    ScriptResponse, TestStatus, VariableScopes,
};

fn run(body: &str, code: &str) -> ScriptOutput {
    let input = ScriptInput {
        phase: Phase::Test,
        variables: VariableScopes::default(),
        request: ScriptRequest {
            method: "POST".into(),
            url: "http://x.test/".into(),
            headers: vec![],
            body: None,
        },
        response: Some(ScriptResponse {
            code: 500,
            status: "Error".into(),
            headers: vec![],
            body: body.into(),
            response_time_ms: 1,
            timings: Default::default(),
            size: body.len() as u64,
        }),
        info: ScriptInfo::default(),
    };
    QuickJsEngine.run(code, &input, &Limits::default()).unwrap()
}

fn all_pass(out: &ScriptOutput) {
    assert_eq!(out.error, None);
    assert!(!out.tests.is_empty());
    for t in &out.tests {
        assert_eq!(t.status, TestStatus::Passed, "{}: {:?}", t.name, t.error);
    }
}

#[test]
fn soap11_fault_and_ok() {
    let fault = r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><s:Fault><faultcode>s:Server</faultcode><faultstring>Boom</faultstring><detail><e:Code xmlns:e="urn:e">42</e:Code></detail></s:Fault></s:Body></s:Envelope>"#;
    let out = run(
        fault,
        r#"pm.test("fault", () => {
            const s = pm.response.soap();
            pm.expect(s.fault.faultcode).to.equal("s:Server");
            pm.expect(s.fault.faultstring).to.equal("Boom");
            pm.expect(s.fault.detail.Code).to.equal("42");
        });"#,
    );
    all_pass(&out);
    let ok = r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><AddResponse xmlns="http://tempuri.org/"><AddResult>5</AddResult></AddResponse></s:Body></s:Envelope>"#;
    let out = run(
        ok,
        r#"pm.test("ok", () => {
            const s = pm.response.soap();
            pm.expect(s.fault).to.equal(null);
            pm.expect(s.body.AddResponse.AddResult).to.equal("5");
        });"#,
    );
    all_pass(&out);
}

#[test]
fn soap12_fault_and_non_soap() {
    let fault = r#"<env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope"><env:Body><env:Fault><env:Code><env:Value>env:Sender</env:Value></env:Code><env:Reason><env:Text xml:lang="en">Bad input</env:Text></env:Reason><env:Detail><m:Max xmlns:m="urn:m">10</m:Max></env:Detail></env:Fault></env:Body></env:Envelope>"#;
    let out = run(
        fault,
        r#"pm.test("fault12", () => {
            const f = pm.response.soap().fault;
            pm.expect(f.faultcode).to.equal("env:Sender");
            pm.expect(f.faultstring).to.equal("Bad input");
            pm.expect(f.detail.Max).to.equal("10");
        });"#,
    );
    all_pass(&out);
    let out = run(
        "<a/>",
        r#"pm.test("throws", () => { pm.expect(() => pm.response.soap()).to.throw(); });"#,
    );
    all_pass(&out);
}
