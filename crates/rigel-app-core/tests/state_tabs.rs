use rigel_app_core::state::draft::Table;
use rigel_app_core::state::tabs::blank_request;
use rigel_app_core::state::{SessionSnapshot, TabKind, Workspace};
use rigel_model::Request;

fn r(name: &str) -> Request {
    Request::new(name, "GET", format!("https://h/{name}"))
}

fn titles(ws: &Workspace) -> Vec<String> {
    ws.tabs().into_iter().map(|t| t.title).collect()
}

#[test]
fn open_focuses_existing_and_new_tabs() {
    let mut ws = Workspace::new(8);
    let a = ws.open_request(0, "a.req.toml", r("a"));
    let b = ws.open_request(0, "b.req.toml", r("b"));
    assert_eq!(ws.active(), Some(b));
    assert_eq!(ws.open_request(0, "a.req.toml", r("a")), a);
    assert_eq!(ws.active(), Some(a));
    assert_eq!(ws.len(), 2);
    // Same path in another collection is a different tab.
    let c = ws.open_request(1, "a.req.toml", r("a"));
    assert_ne!(c, a);
}

#[test]
fn dirty_tracking_and_save() {
    let mut ws = Workspace::new(8);
    let a = ws.open_request(0, "a", r("a"));
    assert!(!ws.is_dirty(a));
    ws.draft_mut(a).unwrap().set_method("POST");
    assert!(ws.is_dirty(a));
    assert!(ws.tabs()[0].dirty);
    ws.mark_saved(a, None);
    assert!(!ws.is_dirty(a));
}

#[test]
fn scratch_tabs_and_save_as() {
    let mut ws = Workspace::new(8);
    let s = ws.open_scratch(blank_request());
    assert!(
        !ws.is_dirty(s),
        "a blank scratch tab closes without a prompt"
    );
    ws.draft_mut(s).unwrap().set_url_text("https://x/y");
    assert!(ws.is_dirty(s));
    ws.mark_saved(s, Some((0, "x/y.req.toml".into())));
    assert!(!ws.is_dirty(s));
    assert!(matches!(ws.tabs()[0].kind, TabKind::Saved { .. }));
    // Opening that request now focuses the same tab.
    assert_eq!(ws.open_request(0, "x/y.req.toml", r("y")), s);
}

#[test]
fn close_focuses_neighbour_and_reopen_restores_edits() {
    let mut ws = Workspace::new(8);
    let a = ws.open_request(0, "a", r("a"));
    let b = ws.open_request(0, "b", r("b"));
    let c = ws.open_request(0, "c", r("c"));
    ws.focus(b);
    ws.draft_mut(b).unwrap().set_name("b-edited");
    assert!(ws.close(b));
    assert_eq!(ws.active(), Some(c), "right neighbour takes focus");
    assert_eq!(titles(&ws), ["a", "c"]);
    let b2 = ws.reopen_closed().unwrap();
    assert_eq!(ws.active(), Some(b2));
    assert_eq!(
        titles(&ws),
        ["a", "b-edited", "c"],
        "restored at its old position"
    );
    assert!(ws.is_dirty(b2));
    assert!(ws.close(c) && ws.close(b2));
    assert_eq!(ws.active(), Some(a));
    assert!(ws.close(a));
    assert_eq!(ws.active(), None);
    assert!(ws.reopen_closed().is_some());
}

#[test]
fn reopen_focuses_if_already_open_again() {
    let mut ws = Workspace::new(8);
    let a = ws.open_request(0, "a", r("a"));
    ws.open_request(0, "b", r("b"));
    ws.close(a);
    let a2 = ws.open_request(0, "a", r("a"));
    assert_eq!(ws.reopen_closed(), Some(a2));
    assert_eq!(ws.len(), 2);
}

#[test]
fn close_others_and_right_skip_pinned() {
    let mut ws = Workspace::new(8);
    let ids: Vec<_> = ["a", "b", "c", "d", "e"]
        .iter()
        .map(|n| ws.open_request(0, n, r(n)))
        .collect();
    ws.pin(ids[4], true);
    assert_eq!(
        titles(&ws),
        ["e", "a", "b", "c", "d"],
        "pinned moves to front"
    );
    let closed = ws.close_right(ids[1]);
    assert_eq!(closed.len(), 2);
    assert_eq!(titles(&ws), ["e", "a", "b"]);
    ws.open_request(0, "z", r("z"));
    let closed = ws.close_others(ids[0]);
    assert_eq!(closed.len(), 2, "b and z closed, pinned e kept");
    assert_eq!(titles(&ws), ["e", "a"]);
    assert_eq!(ws.active(), Some(ids[0]));
}

#[test]
fn pin_unpin_and_reorder_stay_in_zone() {
    let mut ws = Workspace::new(8);
    let a = ws.open_request(0, "a", r("a"));
    let b = ws.open_request(0, "b", r("b"));
    let c = ws.open_request(0, "c", r("c"));
    ws.pin(c, true);
    ws.pin(b, true);
    assert_eq!(titles(&ws), ["c", "b", "a"]);
    ws.move_tab(a, 0);
    assert_eq!(
        titles(&ws),
        ["c", "b", "a"],
        "unpinned cannot enter the pinned zone"
    );
    ws.move_tab(c, 99);
    assert_eq!(
        titles(&ws),
        ["b", "c", "a"],
        "pinned cannot leave the pinned zone"
    );
    ws.pin(c, false);
    assert_eq!(titles(&ws), ["b", "c", "a"]);
    assert!(ws.tabs()[0].pinned && !ws.tabs()[1].pinned);
    ws.move_tab(a, 1);
    assert_eq!(titles(&ws), ["b", "a", "c"]);
}

#[test]
fn duplicate_makes_an_unsaved_copy_next_to_it() {
    let mut ws = Workspace::new(8);
    let a = ws.open_request(0, "a", r("a"));
    ws.open_request(0, "b", r("b"));
    ws.draft_mut(a).unwrap().add_row(Table::Headers, "X", "1");
    let d = ws.duplicate(a).unwrap();
    assert_eq!(titles(&ws), ["a", "a Copy", "b"]);
    assert_eq!(ws.active(), Some(d));
    assert!(ws.is_dirty(d));
    assert_eq!(ws.draft(d).unwrap().request().headers.len(), 1);
    assert_eq!(ws.tabs()[1].kind, TabKind::Scratch);
}

#[test]
fn next_prev_wrap() {
    let mut ws = Workspace::new(8);
    let a = ws.open_request(0, "a", r("a"));
    let b = ws.open_request(0, "b", r("b"));
    let c = ws.open_request(0, "c", r("c"));
    assert_eq!(ws.next_tab(), Some(a));
    assert_eq!(ws.prev_tab(), Some(c));
    assert_eq!(ws.prev_tab(), Some(b));
    assert_eq!(ws.focus_index(0), Some(a));
    assert_eq!(ws.focus_index(9), None);
}

#[test]
fn live_editor_budget_evicts_lru_and_rehydrates_with_edits() {
    let mut ws = Workspace::new(2);
    let a = ws.open_request(0, "a", r("a"));
    ws.draft_mut(a).unwrap().set_name("a-dirty");
    ws.draft_mut(a).unwrap().add_row(Table::Params, "q", "1");
    let b = ws.open_request(0, "b", r("b"));
    let c = ws.open_request(0, "c", r("c"));
    assert_eq!(ws.live_count(), 2);
    assert_eq!(ws.take_evicted(), vec![a], "least recently used goes first");
    assert!(ws.draft(a).is_none());
    assert!(ws.is_dirty(a), "snapshot remembers dirtiness");
    assert_eq!(titles(&ws)[0], "a-dirty");
    // Touching a restores it from the snapshot, with edits and url text.
    let d = ws.draft_mut(a).unwrap();
    assert_eq!(d.request().name, "a-dirty");
    assert_eq!(d.url_text(), "https://h/a?q=1");
    assert_eq!(ws.live_count(), 2);
    let ev = ws.take_evicted();
    assert_eq!(ev, vec![b]);
    assert!(ws.draft(c).is_some());
    // Clean evicted tabs hold no copy of the request, but rehydrate fine.
    ws.focus(b);
    assert_eq!(ws.draft(b).unwrap().request().name, "b");
    assert!(!ws.is_dirty(b));
}

#[test]
fn active_tab_is_never_evicted() {
    let mut ws = Workspace::new(1);
    let a = ws.open_request(0, "a", r("a"));
    let b = ws.open_request(0, "b", r("b"));
    assert!(ws.draft(b).is_some());
    assert!(ws.draft(a).is_none());
    ws.focus(a);
    assert!(ws.draft(a).is_some());
    assert!(ws.draft(b).is_none());
}

#[test]
fn session_snapshot_round_trips_through_json() {
    let mut ws = Workspace::new(2);
    let a = ws.open_request(0, "a.req.toml", r("a"));
    let b = ws.open_request(1, "b.req.toml", r("b"));
    let s = ws.open_scratch(blank_request());
    ws.draft_mut(a).unwrap().set_url_text("https://h/a?x=1&y=2");
    ws.draft_mut(a)
        .unwrap()
        .set_row_enabled(Table::Params, 0, false);
    ws.draft_mut(s).unwrap().set_url_text("https://scratch/:id");
    ws.draft_mut(s).unwrap().set_path_var(0, "7");
    ws.pin(b, true);
    ws.set_scroll(a, (10.0, 20.0));
    ws.focus(a);

    let snap = ws.snapshot();
    let json = serde_json::to_string(&snap).unwrap();
    let back: SessionSnapshot = serde_json::from_str(&json).unwrap();
    assert_eq!(back, snap);

    let mut ws2 = Workspace::restore(back, 2, |c, p| match (c, p) {
        (0, "a.req.toml") => Some(r("a")),
        (1, "b.req.toml") => Some(r("b")),
        _ => None,
    });
    assert_eq!(titles(&ws2), titles(&ws));
    assert_eq!(ws2.live_count(), 1, "only the active tab is restored live");
    let infos = ws2.tabs();
    assert_eq!(
        infos.iter().map(|t| t.dirty).collect::<Vec<_>>(),
        ws.tabs().iter().map(|t| t.dirty).collect::<Vec<_>>()
    );
    let a2 = infos.iter().find(|t| t.title == "a").unwrap().id;
    assert_eq!(ws2.active(), Some(a2));
    assert_eq!(ws2.draft(a2).unwrap().url_text(), "https://h/a?y=2");
    assert_eq!(ws2.scroll(a2), Some((10.0, 20.0)));
    let s2 = infos
        .iter()
        .find(|t| t.kind == TabKind::Scratch)
        .unwrap()
        .id;
    assert_eq!(ws2.draft_mut(s2).unwrap().path_vars()[0].value, "7");
}

#[test]
fn restore_handles_missing_files() {
    let mut ws = Workspace::new(4);
    let a = ws.open_request(0, "gone", r("gone"));
    ws.open_request(0, "dirty-gone", r("dg"));
    ws.draft_mut(ws.active().unwrap()).unwrap().set_name("kept");
    ws.focus(a);
    let ws2 = Workspace::restore(ws.snapshot(), 4, |_, _| None);
    assert_eq!(
        titles(&ws2),
        ["kept"],
        "clean tab dropped, dirty one becomes scratch"
    );
    assert_eq!(ws2.tabs()[0].kind, TabKind::Scratch);
}
