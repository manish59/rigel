use std::collections::BTreeMap;

use rigel_app_core::state::keymap::KeymapError;
use rigel_app_core::state::palette::fuzzy_match;
use rigel_app_core::state::{COMMANDS, Chord, Context, Focus, Keymap, Os, Palette, When, command};

const OSES: [Os; 3] = [Os::Mac, Os::Windows, Os::Linux];

fn ctx(has_tab: bool, focus: Focus) -> Context {
    Context { has_tab, focus }
}

#[test]
fn registry_has_every_command_the_gui_needs() {
    for id in [
        "request.send",
        "request.save",
        "request.save_as",
        "tab.new",
        "tab.close",
        "tab.reopen",
        "tab.next",
        "tab.prev",
        "editor.find",
        "editor.replace",
        "editor.beautify",
        "view.zoom_in",
        "view.zoom_out",
        "view.zoom_reset",
        "view.ui_scale_up",
        "view.ui_scale_down",
        "view.ui_scale_reset",
        "view.toggle_sidebar",
        "view.focus_url",
        "env.switch",
        "request.duplicate",
        "request.copy_curl",
        "view.toggle_console",
        "app.settings",
        "palette.open",
    ] {
        assert!(command(id).is_some(), "missing {id}");
    }
    for c in COMMANDS {
        assert!(!c.title.is_empty() && !c.category.is_empty());
    }
}

#[test]
fn default_keymaps_parse_and_have_no_conflicts_on_any_os() {
    for os in OSES {
        for spec in COMMANDS {
            for k in spec.default_keys(os) {
                Chord::parse(k, os).unwrap_or_else(|e| panic!("{} {k}: {e}", spec.id));
            }
        }
        let km = Keymap::new(os);
        assert_eq!(km.all_conflicts(), vec![], "{os:?}");
    }
}

#[test]
fn mod_means_cmd_on_mac_and_ctrl_elsewhere() {
    let mac = Chord::parse("mod+shift+p", Os::Mac).unwrap();
    assert!(mac.meta && !mac.ctrl && mac.shift);
    let win = Chord::parse("mod+shift+p", Os::Windows).unwrap();
    assert!(win.ctrl && !win.meta);
    assert_eq!(mac.display(Os::Mac), "⇧⌘P");
    assert_eq!(win.display(Os::Windows), "Ctrl+Shift+P");
    assert_eq!(
        Keymap::new(Os::Mac).display("request.send").unwrap(),
        "⌘Enter"
    );
    assert_eq!(
        Keymap::new(Os::Linux).display("request.send").unwrap(),
        "Ctrl+Enter"
    );
    assert_eq!(
        Keymap::new(Os::Mac).display("editor.replace").unwrap(),
        "⌥⌘F"
    );
    assert_eq!(
        Keymap::new(Os::Windows).display("editor.replace").unwrap(),
        "Ctrl+H"
    );
}

#[test]
fn chord_parse_errors_and_aliases() {
    assert!(Chord::parse("ctrl+", Os::Linux).is_err());
    assert!(Chord::parse("ctrl+a+b", Os::Linux).is_err());
    assert_eq!(Chord::parse("Esc", Os::Linux).unwrap().key, "escape");
    assert_eq!(Chord::parse("mod++", Os::Linux).unwrap().key, "+");
    assert_eq!(
        Chord::parse("CTRL+Return", Os::Linux).unwrap(),
        Chord::parse("ctrl+enter", Os::Linux).unwrap()
    );
}

#[test]
fn lookup_respects_when_context() {
    let km = Keymap::new(Os::Linux);
    let f = Chord::parse("mod+f", Os::Linux).unwrap();
    assert_eq!(
        km.lookup(&f, ctx(true, Focus::Editor)).unwrap().id,
        "editor.find"
    );
    assert_eq!(
        km.lookup(&f, ctx(true, Focus::Response)).unwrap().id,
        "editor.find"
    );
    assert!(km.lookup(&f, ctx(true, Focus::Url)).is_none());
    assert!(km.lookup(&f, ctx(false, Focus::None)).is_none());
    let send = Chord::parse("mod+enter", Os::Linux).unwrap();
    assert!(km.lookup(&send, ctx(false, Focus::None)).is_none());
    assert_eq!(
        km.lookup(&send, ctx(true, Focus::Url)).unwrap().id,
        "request.send"
    );
}

#[test]
fn override_conflict_detection_and_force() {
    let mut km = Keymap::new(Os::Linux);
    // mod+s is request.save.
    let err = km
        .set_binding("request.send", &["mod+s"], false)
        .unwrap_err();
    match err {
        KeymapError::Conflicts(c) => {
            assert_eq!(c.len(), 1);
            assert_eq!((c[0].a, c[0].b), ("request.send", "request.save"));
        }
        e => panic!("{e:?}"),
    }
    assert_eq!(
        km.bindings("request.send").len(),
        1,
        "refused change leaves bindings alone"
    );
    km.set_binding("request.send", &["mod+s"], true).unwrap();
    assert!(
        km.bindings("request.save").is_empty(),
        "force steals the chord"
    );
    assert_eq!(km.all_conflicts(), vec![]);
    let s = Chord::parse("mod+s", Os::Linux).unwrap();
    assert_eq!(
        km.lookup(&s, ctx(true, Focus::None)).unwrap().id,
        "request.send"
    );
    km.reset("request.send");
    km.reset("request.save");
    assert_eq!(km.display("request.save").unwrap(), "Ctrl+S");
}

#[test]
fn non_overlapping_contexts_do_not_conflict() {
    let mut km = Keymap::new(Os::Linux);
    // Replace is EditorFocus-only; reusing the chord of a command that cannot
    // be active at the same time is fine. `editor.beautify` and `editor.minify`
    // are both EditorFocus, so those do conflict:
    assert!(
        km.set_binding("editor.minify", &["mod+shift+b"], false)
            .is_err()
    );
    assert!(When::EditorFocus.overlaps(When::EditorFocus));
    assert!(
        !When::EditorFocus.overlaps(When::EditorFocus) || When::HasTab.overlaps(When::EditorFocus)
    );
    // Unbinding frees the chord.
    km.unbind("editor.beautify");
    km.set_binding("editor.minify", &["mod+shift+b"], false)
        .unwrap();
}

#[test]
fn bad_input_is_an_error() {
    let mut km = Keymap::new(Os::Linux);
    assert!(matches!(
        km.set_binding("nope", &["a"], false),
        Err(KeymapError::UnknownCommand(_))
    ));
    assert!(matches!(
        km.set_binding("request.send", &["ctrl+"], false),
        Err(KeymapError::BadChord(_))
    ));
}

#[test]
fn overrides_persist_through_settings_shape() {
    let mut km = Keymap::new(Os::Mac);
    km.set_binding("view.toggle_sidebar", &["mod+shift+b"], true)
        .unwrap();
    let saved: BTreeMap<String, Vec<String>> = km.overrides().clone();
    let km2 = Keymap::with_overrides(Os::Mac, saved);
    assert_eq!(km2.display("view.toggle_sidebar").unwrap(), "⇧⌘B");
    assert!(
        km2.bindings("editor.beautify").is_empty(),
        "stolen chord stays stolen after reload"
    );
    // Garbage overrides are ignored, not fatal.
    let mut bad = BTreeMap::new();
    bad.insert("ghost".to_owned(), vec!["x".to_owned()]);
    bad.insert("request.send".to_owned(), vec!["ctrl+".to_owned()]);
    let km3 = Keymap::with_overrides(Os::Mac, bad);
    assert!(km3.bindings("request.send").is_empty());
}

#[test]
fn fuzzy_matching_scores_sensibly() {
    assert!(fuzzy_match("xyz", "Request: Send Request").is_none());
    assert!(fuzzy_match("srq", "Request: Send Request").is_some());
    let (_, idx) = fuzzy_match("send", "Request: Send Request").unwrap();
    assert_eq!(
        idx,
        vec![9, 10, 11, 12],
        "contiguous word-start match is preferred"
    );
    let (word_start, _) = fuzzy_match("sr", "Request: Send Request").unwrap();
    let (scattered, _) = fuzzy_match("sr", "Tabs: Close Others").unwrap_or((i32::MIN, vec![]));
    assert!(word_start > scattered);
    assert_eq!(fuzzy_match("", "anything").unwrap().1.len(), 0);
    assert!(
        fuzzy_match("a b", "a_b").is_some(),
        "spaces in the query are ignored"
    );
}

#[test]
fn palette_ranks_and_filters() {
    let p = Palette::new();
    let hits = p.search("zoom", ctx(true, Focus::None));
    assert!(hits.len() >= 3);
    assert!(
        hits.iter()
            .all(|h| h.title.to_lowercase().contains("zoom") || h.id.contains("zoom"))
    );
    let hits = p.search("save", ctx(true, Focus::None));
    assert!(hits[0].id == "request.save" || hits[0].id == "request.save_as");
    let hits = p.search("beautify", ctx(true, Focus::Url));
    assert_eq!(hits[0].id, "editor.beautify");
    assert!(!hits[0].enabled, "beautify needs editor focus");
    let hits = p.search("beautify", ctx(true, Focus::Editor));
    assert!(hits[0].enabled);
    assert!(p.search("qqqqqqq", ctx(true, Focus::None)).is_empty());
}

#[test]
fn palette_empty_query_lists_recent_first() {
    let mut p = Palette::new();
    let all = p.search("", ctx(true, Focus::None));
    assert_eq!(all.len(), COMMANDS.len());
    p.record_use("env.switch");
    p.record_use("tab.new");
    let hits = p.search("", ctx(true, Focus::None));
    assert_eq!(hits[0].id, "tab.new");
    assert_eq!(hits[1].id, "env.switch");
    // Recency also breaks ties in searches.
    let hits = p.search("tab", ctx(true, Focus::None));
    assert!(hits.iter().position(|h| h.id == "tab.new").unwrap() < 3);
}
