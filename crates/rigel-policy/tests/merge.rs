//! Property-style tests: merging levels can only restrict, never loosen.
//! A small xorshift generator keeps the cases deterministic without new deps.

use rigel_policy::{
    ExportContext, ExportKind, Level, Limits, Location, PluginContext, Policy, PolicyFile,
    RequestFacts, RuleSpec, RunContext, SendContext,
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len())]
    }
    fn subset(&mut self, xs: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = xs
            .iter()
            .filter(|_| self.chance(40))
            .map(|s| (*s).to_owned())
            .collect();
        if out.is_empty() {
            out.push(self.pick(xs).to_owned());
        }
        out
    }
}

const ENVS: &[&str] = &["prod", "prod*", "staging", "dev", "*"];
const COLLS: &[&str] = &["payments", "pay*", "search"];
const HOSTS: &[&str] = &[
    "api.example.com",
    "*.example.com",
    "10.0.0.5",
    "[::1]",
    "localhost",
    "bücher.example",
    "evil.com",
];
const METHODS: &[&str] = &["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD"];
const CIDRS: &[&str] = &["10.0.0.0/8", "192.168.0.0/16", "fd00::/8", "127.0.0.0/8"];

fn random_rule(rng: &mut Rng, n: usize) -> RuleSpec {
    let mut r = RuleSpec {
        id: format!("r{n}"),
        ..RuleSpec::default()
    };
    if rng.chance(40) {
        r.envs = rng.subset(ENVS);
    }
    if rng.chance(20) {
        r.collections = rng.subset(COLLS);
    }
    if rng.chance(30) {
        r.hosts = rng.subset(HOSTS);
    }
    if rng.chance(20) {
        r.methods = rng.subset(METHODS);
    }
    loop {
        if rng.chance(25) {
            r.allow_hosts = Some(rng.subset(HOSTS));
        }
        if rng.chance(10) {
            r.allow_cidrs = Some(rng.subset(CIDRS));
        }
        if rng.chance(20) {
            r.deny_hosts = rng.subset(HOSTS);
        }
        if rng.chance(15) {
            r.deny_cidrs = rng.subset(CIDRS);
        }
        r.no_private_networks = rng.chance(15);
        if rng.chance(15) {
            r.allow_methods = Some(rng.subset(METHODS));
        }
        if rng.chance(20) {
            r.deny_methods = rng.subset(METHODS);
        }
        r.read_only = rng.chance(10);
        r.require_tls = rng.chance(15);
        if rng.chance(15) {
            r.max_timeout_ms = Some(1 + rng.next() % 10_000);
        }
        if rng.chance(15) {
            r.max_response_bytes = Some(1 + rng.next() % 100_000);
        }
        r.forbid_insecure_tls = rng.chance(10);
        r.forbid_request_proxy = rng.chance(10);
        r.forbid_secret_export = rng.chance(10);
        r.confirm = rng.chance(15);
        r.require_auth = rng.chance(10);
        if r.compile(Level::Org).is_ok() {
            return r;
        }
    }
}

fn random_file(rng: &mut Rng) -> PolicyFile {
    let mut f = PolicyFile {
        version: 1,
        ..PolicyFile::default()
    };
    for i in 0..rng.below(5) {
        f.rules.push(random_rule(rng, i));
    }
    if rng.chance(25) {
        f.execution.allow = Some(rng.subset(&["local", "runner:ci-1", "runner:*", "runner:lab"]));
    }
    if rng.chance(25) {
        f.plugins.allow = Some(rng.subset(&["acme.*", "acme.lint", "other.*"]));
    }
    if rng.chance(15) {
        f.plugins.deny = rng.subset(&["acme.lint", "*.bad"]);
    }
    f
}

const URLS: &[&str] = &[
    "https://api.example.com/x",
    "http://api.example.com/x",
    "https://www.example.com/",
    "http://10.0.0.5:8080/",
    "https://10.1.2.3/",
    "http://[::1]:3000/",
    "http://localhost/",
    "https://bücher.example/",
    "https://evil.com/",
    "http://192.168.1.1/",
    "http://[::ffff:127.0.0.1]/",
    "not a url",
];

#[derive(Clone, Copy)]
struct Case {
    env: Option<&'static str>,
    coll: Option<&'static str>,
    method: &'static str,
    url: &'static str,
    timeout: Option<u64>,
    verify: bool,
    proxy: bool,
    auth: Option<bool>,
}

fn random_case(rng: &mut Rng) -> Case {
    Case {
        env: [
            None,
            Some("prod"),
            Some("production"),
            Some("staging"),
            Some("dev"),
        ][rng.below(5)],
        coll: [None, Some("payments"), Some("search")][rng.below(3)],
        method: rng.pick(METHODS),
        url: rng.pick(URLS),
        timeout: [None, Some(500), Some(20_000)][rng.below(3)],
        verify: rng.chance(70),
        proxy: rng.chance(20),
        auth: [None, Some(true), Some(false)][rng.below(3)],
    }
}

fn send_severity(p: &Policy, c: &Case) -> u8 {
    let mut ctx = SendContext::new(c.method, c.url);
    ctx.environment = c.env;
    ctx.collection = c.coll;
    ctx.timeout_ms = c.timeout;
    ctx.verify_tls = c.verify;
    ctx.request_proxy = c.proxy;
    ctx.has_auth = c.auth;
    p.evaluate_send(&ctx).severity()
}

fn run_severity(p: &Policy, c: &Case, loc: &Location) -> u8 {
    let ctx = RunContext {
        environment: c.env,
        collection: c.coll,
        location: loc.clone(),
        requests: vec![RequestFacts {
            name: "r".into(),
            method: c.method.into(),
            url: c.url.into(),
            timeout_ms: c.timeout,
            verify_tls: c.verify,
            request_proxy: c.proxy,
            has_auth: c.auth.unwrap_or(true),
            content: rigel_policy::ContentRead::NotInspected,
        }],
    };
    p.evaluate_run(&ctx).severity()
}

fn compile(f: &PolicyFile, level: Level) -> Policy {
    f.compile(level).unwrap()
}

#[test]
fn merging_never_loosens_a_decision() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let locs = [
        Location::Local,
        Location::Runner("ci-1".into()),
        Location::Runner("lab".into()),
    ];
    for _ in 0..400 {
        let (fa, fb, fc) = (
            random_file(&mut rng),
            random_file(&mut rng),
            random_file(&mut rng),
        );
        let (a, b, c) = (
            compile(&fa, Level::Org),
            compile(&fb, Level::Team),
            compile(&fc, Level::Local),
        );
        let merged = Policy::merge(vec![a.clone(), b.clone(), c.clone()]);
        for _ in 0..40 {
            let case = random_case(&mut rng);
            let m = send_severity(&merged, &case);
            for part in [&a, &b, &c] {
                assert!(
                    m >= send_severity(part, &case),
                    "merge loosened a send decision"
                );
            }
            let loc = &locs[rng.below(3)];
            let m = run_severity(&merged, &case, loc);
            for part in [&a, &b, &c] {
                assert!(
                    m >= run_severity(part, &case, loc),
                    "merge loosened a run decision"
                );
            }
            // A deny from a higher level survives any lower level.
            if send_severity(&a, &case) == 2 {
                assert_eq!(send_severity(&merged, &case), 2);
            }
        }
    }
}

#[test]
fn merge_order_does_not_change_decisions() {
    let mut rng = Rng(0x1234_5678_9abc_def1);
    for _ in 0..200 {
        let files = [
            random_file(&mut rng),
            random_file(&mut rng),
            random_file(&mut rng),
        ];
        let levels = [Level::Org, Level::Team, Level::Workspace];
        let ps: Vec<Policy> = files
            .iter()
            .zip(levels)
            .map(|(f, l)| compile(f, l))
            .collect();
        let fwd = Policy::merge(ps.clone());
        let rev = Policy::merge(ps.into_iter().rev().collect());
        for _ in 0..40 {
            let case = random_case(&mut rng);
            assert_eq!(send_severity(&fwd, &case), send_severity(&rev, &case));
        }
    }
}

#[test]
fn merged_limits_are_the_smallest() {
    let mut rng = Rng(42);
    let min = |a: Option<u64>, b: Option<u64>| match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    for _ in 0..300 {
        let (a, b) = (
            compile(&random_file(&mut rng), Level::Org),
            compile(&random_file(&mut rng), Level::Local),
        );
        let m = Policy::merge(vec![a.clone(), b.clone()]);
        for env in [None, Some("prod"), Some("dev")] {
            let (la, lb, lm) = (
                a.limits(env, None),
                b.limits(env, None),
                m.limits(env, None),
            );
            assert_eq!(
                lm,
                Limits {
                    max_timeout_ms: min(la.max_timeout_ms, lb.max_timeout_ms),
                    max_response_bytes: min(la.max_response_bytes, lb.max_response_bytes),
                }
            );
        }
    }
}

#[test]
fn merged_plugins_exports_and_obligations_only_tighten() {
    let mut rng = Rng(7);
    let ids = ["acme.lint", "acme.fmt", "other.x", "tool.bad"];
    for _ in 0..300 {
        let (a, b) = (
            compile(&random_file(&mut rng), Level::Org),
            compile(&random_file(&mut rng), Level::Workspace),
        );
        let m = Policy::merge(vec![a.clone(), b.clone()]);
        for id in ids {
            let ctx = PluginContext { id };
            let s = m.evaluate_plugin(&ctx).severity();
            assert!(s >= a.evaluate_plugin(&ctx).severity());
            assert!(s >= b.evaluate_plugin(&ctx).severity());
        }
        for env in [None, Some("prod"), Some("dev")] {
            let ex = ExportContext {
                kind: ExportKind::File,
                what: "environment",
                environment: env,
                collection: None,
                includes_secrets: true,
            };
            let s = m.evaluate_export(&ex).severity();
            assert!(s >= a.evaluate_export(&ex).severity());
            assert!(s >= b.evaluate_export(&ex).severity());
            let (oa, ob, om) = (
                a.obligations(env, None),
                b.obligations(env, None),
                m.obligations(env, None),
            );
            assert!(om.openapi_validation >= (oa.openapi_validation | ob.openapi_validation));
            assert!(om.breaking_change_gate >= (oa.breaking_change_gate | ob.breaking_change_gate));
        }
    }
}

#[test]
fn a_local_file_cannot_loosen_an_org_deny() {
    let org = Policy::parse(
        "version = 1\n[[rule]]\nid=\"ro\"\nenvs=[\"prod\"]\nread_only=true\n[[rule]]\nid=\"np\"\nno_private_networks=true",
        Level::Org,
    )
    .unwrap();
    // A local file that tries every loosening it can think of.
    let local = Policy::parse(
        "version = 1\n[[rule]]\nid=\"ro\"\nenvs=[\"prod\"]\nallow_methods=[\"POST\",\"DELETE\"]\n[[rule]]\nid=\"open\"\nallow_hosts=[\"127.0.0.1\"]\ndeny_methods=[\"TRACE\"]",
        Level::Local,
    )
    .unwrap();
    let merged = Policy::merge(vec![local, org]);
    let mut c = SendContext::new("POST", "https://api.example.com/");
    c.environment = Some("prod");
    assert_eq!(merged.evaluate_send(&c).severity(), 2);
    let c = SendContext::new("GET", "http://127.0.0.1/");
    assert_eq!(merged.evaluate_send(&c).severity(), 2);
    // Only the org rule appears in the reason for the private address.
    let rigel_policy::Decision::Deny(r) = merged.evaluate_send(&c) else {
        panic!()
    };
    assert_eq!(r.rule, "org/np");
}
