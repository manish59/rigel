//! Window test for the app settings view: edits emit events, invalid input does not.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{AppContext as _, TestAppContext};
use rigel_model::ProxyMode;

use super::prefs::NetPrefs;
use super::{AppSettingsEvent, AppSettingsInit, AppSettingsView, Field};
use crate::model::ThemeMode;

fn init(cx: &mut gpui::App) -> AppSettingsInit {
    AppSettingsInit {
        prefs: NetPrefs::default(),
        theme: ThemeMode::System,
        editor_px: 13.0,
        outside_files: crate::model::OutsideFiles::Ask,
        updater: cx.new(|cx| {
            crate::updater::Updater::new(rigel_update::UserSettings::default(), true, cx)
        }),
        open_updates: false,
        script_lang: rigel_model::ScriptLang::Python,
        autosave: crate::model::AutosaveMode::Pause,
        assistants_env: super::assistants::Env {
            lib: rigel_mcp::install::Env::default(),
            path_var: None,
            exe_dir: None,
            cli: None,
        },
    }
}

#[gpui::test]
async fn edits_emit_events_and_invalid_input_is_held_back(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, false);
    });
    let (view, vcx) = cx.add_window_view(|window, cx| AppSettingsView::new(init(cx), window, cx));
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
    // Files outside the collection: Ask / Copy / Use in place, reported as chosen.
    view.update(vcx, |v, cx| v.choose("outside", 2, cx));
    assert!(matches!(
        seen.borrow().last(),
        Some(AppSettingsEvent::OutsideFiles(
            crate::model::OutsideFiles::InPlace
        ))
    ));
    // Default script language: Python first, JavaScript switches it.
    view.update(vcx, |v, cx| v.choose("script_lang", 1, cx));
    assert!(matches!(
        seen.borrow().last(),
        Some(AppSettingsEvent::ScriptLang(rigel_model::ScriptLang::Js))
    ));
    view.update(vcx, |v, cx| {
        v.section = super::Section::Scripting;
        cx.notify();
    });
    // Rendering the window does not panic.
    vcx.run_until_parked();
}

#[gpui::test]
async fn updates_section_renders_every_state_and_honors_locks(cx: &mut TestAppContext) {
    use crate::updater::{Phase, UpdaterEvent};
    use rigel_update::Channel;

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::set_dark(cx, true);
    });
    let (view, vcx) = cx.add_window_view(|window, cx| {
        let mut init = init(cx);
        init.open_updates = true;
        AppSettingsView::new(init, window, cx)
    });
    let updater = view.read_with(vcx, |v, _| v.updater.clone());
    let persisted: Rc<RefCell<Vec<rigel_update::UserSettings>>> = Rc::default();
    let p2 = persisted.clone();
    let _sub = vcx.update(|_, cx| {
        cx.subscribe(&updater, move |_, ev: &UpdaterEvent, _| match ev {
            UpdaterEvent::Persist(u) => p2.borrow_mut().push(u.clone()),
        })
    });

    // Every screen state renders.
    for state in [
        "uptodate",
        "checking",
        "available",
        "downloading",
        "verifying",
        "preparing",
        "ready",
        "error",
        "managed",
        "disabled",
        "package",
    ] {
        updater.update(vcx, |u, cx| {
            super::update_demo::apply(u, state);
            cx.notify();
        });
        vcx.run_until_parked();
    }

    // Managed: the channel is locked and changes are ignored.
    updater.update(vcx, |u, cx| {
        super::update_demo::apply(u, "managed");
        u.set_channel(Channel::Beta, cx);
        assert_eq!(u.eff.channel, Channel::Stable);
    });
    // Disabled by policy: checks never start.
    updater.update(vcx, |u, cx| {
        super::update_demo::apply(u, "disabled");
        u.demo = false;
        u.phase = Phase::Idle;
        u.check_now(cx);
        assert!(matches!(u.phase, Phase::Idle));
    });

    // Unmanaged: switching the channel persists the choice.
    let other = updater.update(vcx, |u, cx| {
        super::update_demo::apply(u, "uptodate");
        u.demo = false;
        // Only the mirror is managed (channel stays the user's choice); it points at a
        // closed local port so the check that follows never touches the network.
        u.managed = Default::default();
        u.managed.updates.base_url = Some("http://127.0.0.1:9".into());
        u.eff = rigel_update::policy::effective(&u.user, &u.managed);
        // Switch to the channel this build does not follow by default (a beta build
        // starts on Beta).
        let other = if u.user.channel == Channel::Beta {
            Channel::Stable
        } else {
            Channel::Beta
        };
        u.set_channel(other, cx);
        u.set_auto_download(true, cx);
        other
    });
    vcx.run_until_parked();
    let last = persisted.borrow().last().cloned().unwrap();
    assert_eq!(last.channel, other);
    assert!(last.auto_download);
    // Changing the channel started a check against the local mirror (it fails, since
    // nothing listens there; it may still be in flight here).
    updater.read_with(vcx, |u, _| {
        assert!(
            matches!(&u.phase, Phase::Checking | Phase::Error { .. }),
            "a check should have started"
        );
    });
}
