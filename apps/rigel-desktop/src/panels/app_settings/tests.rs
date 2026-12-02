//! Window test for the app settings view: edits emit events, invalid input does not.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::TestAppContext;
use rigel_model::ProxyMode;

use super::prefs::NetPrefs;
use super::{AppSettingsEvent, AppSettingsInit, AppSettingsView, Field};
use crate::model::ThemeMode;

fn init() -> AppSettingsInit {
    AppSettingsInit {
        prefs: NetPrefs::default(),
        theme: ThemeMode::System,
        editor_px: 13.0,
        allow_outside: false,
    }
}

#[gpui::test]
async fn edits_emit_events_and_invalid_input_is_held_back(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, false);
    });
    let (view, vcx) = cx.add_window_view(|window, cx| AppSettingsView::new(init(), window, cx));
    let seen: Rc<RefCell<Vec<AppSettingsEvent>>> = Rc::default();
    let s2 = seen.clone();
    let _sub = vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, ev: &AppSettingsEvent, _| {
            s2.borrow_mut().push(ev.clone())
        })
    });

    // A custom proxy with a bad URL shows an error and applies nothing.
    view.update(vcx, |v, cx| {
        v.set_mode(ProxyMode::Custom, cx);
        v.typed(Field::ProxyUrl, "proxy:8080", cx);
    });
    view.read_with(vcx, |v, _| assert!(v.proxy_err.is_some()));
    assert!(seen.borrow().is_empty());

    // A valid URL clears the error and emits the new preferences.
    view.update(vcx, |v, cx| {
        v.typed(Field::ProxyUrl, "http://proxy.local:8080", cx)
    });
    view.read_with(vcx, |v, _| assert!(v.proxy_err.is_none()));
    match seen.borrow().last() {
        Some(AppSettingsEvent::Net(p)) => {
            assert_eq!(p.proxy_mode, ProxyMode::Custom);
            assert_eq!(p.proxy_url, "http://proxy.local:8080");
        }
        other => panic!("expected Net, got {other:?}"),
    }

    // Timeout: junk is rejected, a number is kept.
    view.update(vcx, |v, cx| v.typed(Field::Timeout, "abc", cx));
    view.read_with(vcx, |v, _| assert!(v.timeout_err.is_some()));
    view.update(vcx, |v, cx| v.typed(Field::Timeout, "2500", cx));
    view.read_with(vcx, |v, _| {
        assert!(v.timeout_err.is_none());
        assert_eq!(v.prefs().timeout_ms, Some(2500));
    });

    // Editor size is clamped and reported.
    view.update(vcx, |v, cx| v.set_editor_px(500.0, cx));
    assert!(matches!(
        seen.borrow().last(),
        Some(AppSettingsEvent::EditorPx(px)) if *px <= 28.0
    ));
    // Rendering the window does not panic.
    vcx.run_until_parked();
}
