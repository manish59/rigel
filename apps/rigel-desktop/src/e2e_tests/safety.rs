//! Policy and secret references on a real send from the app window. Pairs of
//! `_passes` / `_fails_correctly`: the policy blocks a request or lets it
//! through, a secret reference resolves or the send is refused.

use gpui::TestAppContext;
use rigel_testkit::fixture::Fixture;

use super::{Collection, open_app, send, wait_until};
use crate::exec::RespState;
use crate::panels::host::Tool;

const HEADER: &str = "[[headers]]\nkey = \"X-Tok\"\nvalue = \"{{tok}}\"\n";

/// A collection with one GET request carrying `{{tok}}` in a header, an
/// environment `dev` whose `tok` is a secret holding `reference`, and an
/// optional policy file.
fn setup(app: &Fixture, reference: &str, policy: Option<&str>) -> (Collection, String) {
    let mut c = Collection::new();
    c.file(
        "environments/dev.toml",
        format!(
            "name = \"dev\"\n\n[[variables]]\nkey = \"base\"\nvalue = \"{}\"\n\n[[variables]]\nkey = \"tok\"\nvalue = \"{reference}\"\nsecret = true\n",
            app.url()
        ),
    );
    if let Some(p) = policy {
        c.file(".rigel/policy.toml", p);
    }
    let path = c.request("probe", "GET", "/echo", HEADER, "");
    (c, path)
}

fn run<'a>(
    cx: &'a mut TestAppContext,
    app: &Fixture,
    reference: &str,
    policy: Option<&str>,
) -> (
    super::Shown,
    gpui::Entity<crate::app::AppView>,
    &'a mut gpui::VisualTestContext,
) {
    let (c, path) = setup(app, reference, policy);
    let (view, vcx) = open_app(cx, &c.dir);
    view.update(vcx, |v, cx| v.set_env(Some(0), cx));
    let shown = send(&view, vcx, &path);
    (shown, view, vcx)
}

#[gpui::test]
async fn secret_reference_resolves_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let (shown, _, _) = run(cx, &app, "env://PATH", None);
    assert_eq!(shown.response().status, 200);
    let sent = app.last();
    assert_eq!(
        sent.header("x-tok"),
        Some(std::env::var("PATH").unwrap().as_str()),
        "the reference was replaced by the value before sending"
    );
}

#[gpui::test]
async fn secret_reference_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let (shown, _, _) = run(cx, &app, "env://RIGEL_SURELY_UNSET_VARIABLE_5", None);
    let err = shown.error();
    assert!(
        err.contains("tok") || err.contains("RIGEL_SURELY_UNSET"),
        "{err}"
    );
    assert!(
        app.requests().is_empty(),
        "nothing is sent with a broken secret"
    );
}

const DENY_LOCAL: &str = "version = 1\n[[rule]]\nid = \"no-local\"\ndeny_hosts = [\"127.0.0.1\"]\n";
const DENY_OTHER: &str =
    "version = 1\n[[rule]]\nid = \"no-evil\"\ndeny_hosts = [\"evil.example\"]\n";
const CONFIRM_GET: &str =
    "version = 1\n[[rule]]\nid = \"confirm-get\"\nmethods = [\"GET\"]\nconfirm = true\n";

#[gpui::test]
async fn policy_allows_a_send_to_another_host_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let (shown, view, vcx) = run(cx, &app, "env://PATH", Some(DENY_OTHER));
    assert_eq!(shown.response().status, 200);
    view.read_with(vcx, |v, cx| {
        assert_ne!(v.tools.open, Some(Tool::Safety));
        assert!(v.tools.safety.read(cx).block_rows().is_empty());
    });
}

#[gpui::test]
async fn policy_blocks_a_send_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let (shown, view, vcx) = run(cx, &app, "env://PATH", Some(DENY_LOCAL));
    let err = shown.error();
    assert!(err.contains("no-local"), "the rule is named: {err}");
    assert!(
        app.requests().is_empty(),
        "a blocked send never leaves the app"
    );
    view.read_with(vcx, |v, cx| {
        assert_eq!(v.tools.open, Some(Tool::Safety), "the prompt opens");
        let rows = v.tools.safety.read(cx).block_rows();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].deny);
        assert!(!rows[0].target.contains('?'), "no query in the prompt");
    });
}

#[gpui::test]
async fn policy_confirmation_can_be_approved_and_the_send_goes_out(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let (shown, view, vcx) = run(cx, &app, "env://PATH", Some(CONFIRM_GET));
    assert!(shown.error().contains("confirm-get"), "{}", shown.error());
    assert!(app.requests().is_empty());
    let safety = view.read_with(vcx, |v, _| v.tools.safety.clone());
    safety.read_with(vcx, |s, _| {
        let rows = s.block_rows();
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].deny, "a confirmation, not a denial");
    });
    // Approve: the app closes the prompt and sends again, once approved.
    safety.update(vcx, |s, cx| s.approve_blocked(cx));
    wait_until(vcx, "the approved send", |c| {
        view.read_with(c, |v, cx| {
            v.active_live()
                .is_some_and(|l| matches!(l.resp.read(cx).state(), RespState::Done(_)))
        })
    });
    assert_eq!(app.requests().len(), 1);
    view.read_with(vcx, |v, _| assert_ne!(v.tools.open, Some(Tool::Safety)));
}
