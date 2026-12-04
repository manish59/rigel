//! `{{` variable autocomplete, driven by typing into the real URL bar.

use gpui::{Entity, TestAppContext, VisualTestContext};
use gpui_component::input::InputState;

use super::{Collection, open_app, wait_until};
use crate::app::AppView;

/// Open a collection with an environment, select it and open one request.
fn setup(cx: &mut TestAppContext) -> (Entity<AppView>, &mut VisualTestContext) {
    let mut c = Collection::new();
    c.env(
        "local",
        &[
            ("base_url", "http://localhost:3000"),
            ("api_base", "/api"),
            ("token", "abc"),
        ],
    );
    let p = c.request("one", "GET", "/x", "", "");
    let (view, vcx) = open_app(cx, &c.dir);
    let ix = view.read_with(vcx, |v, _| {
        v.ws.as_ref()
            .unwrap()
            .envs
            .iter()
            .position(|e| e.name == "local")
            .unwrap()
    });
    view.update(vcx, |v, cx| v.set_env(Some(ix), cx));
    vcx.update(|w, app| view.update(app, |v, cx| v.open_request(&p, w, cx)));
    wait_until(vcx, "the request tab", |c| {
        view.read_with(c, |v, _| {
            v.tabs.iter().any(|t| t.src.as_deref() == Some(&*p))
        })
    });
    (view, vcx)
}

/// Empty and focus the URL bar.
fn focus_url(view: &Entity<AppView>, cx: &mut VisualTestContext, text: &str) -> Entity<InputState> {
    let url = view.read_with(cx, |v, _| v.url_input.clone());
    let t = text.to_owned();
    cx.update(|w, app| {
        url.update(app, |s, cx| {
            s.set_value(t, w, cx);
            s.focus(w, cx);
        })
    });
    cx.run_until_parked();
    url
}

fn shown(view: &Entity<AppView>, cx: &mut VisualTestContext) -> Vec<String> {
    let vc = view.read_with(cx, |v, _| v.var_complete.clone());
    vc.read_with(cx, |v, _| v.shown())
}

fn value(url: &Entity<InputState>, cx: &mut VisualTestContext) -> String {
    url.read_with(cx, |s, _| s.value().to_string())
}

#[gpui::test]
async fn typing_braces_in_the_url_lists_variables_and_enter_inserts(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let url = focus_url(&view, cx, "");
    cx.simulate_input("{{");
    cx.run_until_parked();
    let all = shown(&view, cx);
    assert_eq!(&all[..3], ["api_base", "base_url", "token"], "{all:?}");
    assert!(all[3].starts_with('$'), "dynamic variables follow");

    cx.simulate_input("ba");
    cx.run_until_parked();
    let list = shown(&view, cx);
    assert_eq!(list[0], "base_url", "{list:?}");
    assert_eq!(list[1], "api_base", "word matches rank after prefixes");

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(value(&url, cx), "{{base_url}}");
    assert!(shown(&view, cx).is_empty(), "the popup closes");

    // Typing on continues the URL, no popup.
    cx.simulate_input("/users");
    cx.run_until_parked();
    assert_eq!(value(&url, cx), "{{base_url}}/users");
    assert!(shown(&view, cx).is_empty());
}

#[gpui::test]
async fn arrows_tab_escape_and_existing_braces(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let url = focus_url(&view, cx, "");
    cx.simulate_input("{{");
    cx.run_until_parked();
    // Down then Tab picks the second entry.
    cx.simulate_keystrokes("down tab");
    cx.run_until_parked();
    assert_eq!(value(&url, cx), "{{base_url}}");

    // Escape closes without inserting; the URL keeps its text.
    let url = focus_url(&view, cx, "x/");
    cx.simulate_input("{{to");
    cx.run_until_parked();
    assert_eq!(shown(&view, cx)[0], "token");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(shown(&view, cx).is_empty());
    assert_eq!(value(&url, cx), "x/{{to");

    // Ctrl+Space inside an open `{{` reopens; an existing `}}` is not doubled.
    let url = focus_url(&view, cx, "{{tok}}/a");
    cx.update(|w, app| {
        url.update(app, |s, cx| {
            s.set_cursor_position(gpui_component::input::Position::new(0, 5), w, cx)
        })
    });
    cx.simulate_keystrokes("ctrl-space");
    cx.run_until_parked();
    assert_eq!(shown(&view, cx)[0], "token");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(value(&url, cx), "{{token}}/a");
}

#[gpui::test]
async fn dollar_lists_dynamic_variables_and_unknown_names_offer_create(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx);
    let url = focus_url(&view, cx, "");
    cx.simulate_input("{{$gu");
    cx.run_until_parked();
    let list = shown(&view, cx);
    assert_eq!(list[0], "$guid");
    assert!(list.iter().all(|n| n.starts_with('$')), "{list:?}");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(value(&url, cx), "{{$guid}}");

    let url = focus_url(&view, cx, "");
    cx.simulate_input("{{newvar");
    cx.run_until_parked();
    let list = shown(&view, cx);
    assert_eq!(list.last().map(String::as_str), Some("+newvar"), "{list:?}");
    // Pick the create entry: the name is inserted and the env editor opens.
    let n = list.len();
    for _ in 1..n {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(value(&url, cx), "{{newvar}}");
    wait_until(cx, "the environment editor", |c| {
        view.read_with(c, |v, _| v.env_panel.editor.is_some())
    });
}
