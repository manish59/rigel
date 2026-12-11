//! Protocol items are normal editor tabs: clicking one opens a tab (never a
//! sheet) with the kind's badge, sub-tabs and primary action, runs against the
//! testkit servers, saves back with Cmd-S and ends its session when closed.

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_model::{DbSpec, GrpcSpec, Request, RequestKind};
use rigel_testkit::{grpc::GrpcServer, ws};

use super::{Collection, open_app, wait_until};
use crate::app::AppView;
use crate::panels::protocols::bind;
use crate::panels::protocols::messaging::model::Source;
use crate::panels::protocols::model::{ConnState, Dir};
use crate::panels::protocols::tab::ProtoView;

fn item(
    c: &Collection,
    name: &str,
    kind: RequestKind,
    source: Option<Source>,
    edit: impl FnOnce(&mut Request),
) -> String {
    let mut r = bind::starter(name, kind, source);
    r.name = name.to_owned();
    edit(&mut r);
    let rel = format!("{name}.req.toml");
    rigel_model::fs::save_request(&c.dir.join(&rel), &r).unwrap();
    rel
}

fn open(app: &Entity<AppView>, cx: &mut VisualTestContext, path: &str) {
    let p = path.to_owned();
    cx.update(|window, a| app.update(a, |v, cx| v.open_request(&p, window, cx)));
    cx.run_until_parked();
}

fn press_send(app: &Entity<AppView>, cx: &mut VisualTestContext) {
    cx.update(|window, a| app.update(a, |v, cx| v.send(window, cx)));
}

fn press_save(app: &Entity<AppView>, cx: &mut VisualTestContext) {
    cx.update(|window, a| app.update(a, |v, cx| v.save(window, cx)));
    cx.run_until_parked();
}

fn view(app: &Entity<AppView>, cx: &mut VisualTestContext) -> ProtoView {
    app.read_with(cx, |a, _| a.active_proto().map(|p| p.view.clone()))
        .expect("the active tab hosts a protocol item")
}

fn set_target(app: &Entity<AppView>, cx: &mut VisualTestContext, text: &str) {
    let v = view(app, cx);
    let input = app
        .read_with(cx, |_, a| v.bar(a).target)
        .expect("a target input");
    let t = text.to_owned();
    cx.update(|window, a| input.update(a, |s, cx| s.set_value(t, window, cx)));
    cx.run_until_parked();
}

fn dirty(app: &Entity<AppView>, cx: &mut VisualTestContext) -> bool {
    app.read_with(cx, |a, _| a.tabs[a.active].dirty)
}

fn read(c: &Collection, rel: &str) -> String {
    std::fs::read_to_string(c.dir.join(rel)).unwrap()
}

#[gpui::test]
#[allow(clippy::type_complexity)]
async fn every_saved_kind_opens_a_tab_with_its_own_badge_and_sub_tabs(cx: &mut TestAppContext) {
    let c = Collection::new();
    let common = ["Scripts", "Settings", "Docs", "Validation"];
    let cases: Vec<(RequestKind, Option<Source>, &str, Vec<&str>, &str)> = vec![
        (
            RequestKind::Websocket,
            None,
            "WS",
            vec![
                "Message",
                "Headers",
                "Authorization",
                "Connection",
                "Expect",
            ],
            "Connect",
        ),
        (
            RequestKind::Sse,
            None,
            "SSE",
            vec!["Headers", "Authorization", "Connection", "Expect"],
            "Connect",
        ),
        (
            RequestKind::Grpc,
            None,
            "gRPC",
            vec!["Message", "Metadata", "Authorization", "Connection"],
            "Invoke",
        ),
        (
            RequestKind::Kafka,
            None,
            "KAFKA",
            vec!["Message", "Consume", "Connection", "Topics", "Groups"],
            "Produce",
        ),
        (
            RequestKind::Message,
            Some(Source::Redis),
            "REDIS",
            vec![
                "Message",
                "Wait / Subscribe",
                "Connection",
                "Keys",
                "Console",
            ],
            "Publish",
        ),
        (
            RequestKind::Db,
            None,
            "DB",
            vec!["Query", "Connection", "History"],
            "Run",
        ),
    ];
    let paths: Vec<String> = cases
        .iter()
        .enumerate()
        .map(|(i, (k, s, ..))| item(&c, &format!("item{i}"), *k, *s, |_| {}))
        .collect();
    let (app, vcx) = open_app(cx, &c.dir);
    for (i, ((_, _, badge, own, action), path)) in cases.iter().zip(&paths).enumerate() {
        open(&app, vcx, path);
        app.read_with(vcx, |a, cx| {
            assert!(a.tools.open.is_none(), "{badge}: no sheet opens");
            assert_eq!(a.tabs.len(), i + 1, "{badge}: one more tab");
            assert_eq!(a.tabs[a.active].method, *badge, "tab badge");
            let want: Vec<&str> = own.iter().copied().chain(common).collect();
            assert_eq!(a.active_subtab_titles(cx), want, "{badge} sub-tabs");
            let bar = a.active_proto().unwrap().view.bar(cx);
            assert_eq!(bar.badge, *badge, "request bar badge");
            assert_eq!(bar.action, *action, "{badge} primary action");
        });
        // Every sub-tab and response view draws (HTTP panels included).
        let titles = app.read_with(vcx, |a, cx| a.active_subtab_titles(cx));
        for t in titles {
            app.update(vcx, |a, cx| a.open_proto_sub(t, cx));
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
        let views = app.read_with(vcx, |a, cx| {
            a.active_proto().unwrap().view.resp_tabs(cx).len() + 1
        });
        for ix in 0..views {
            app.update(vcx, |a, cx| {
                if let Some(p) = a
                    .tabs
                    .get_mut(a.active)
                    .and_then(|t| t.live.as_mut())
                    .and_then(|l| l.proto.as_mut())
                {
                    p.resp_ix = ix;
                }
                cx.notify();
            });
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
    }
}

#[gpui::test]
async fn websocket_tab_connects_echoes_and_closing_the_tab_disconnects(cx: &mut TestAppContext) {
    let srv = ws::ws_echo();
    let c = Collection::new();
    let url = srv.ws_url();
    let path = item(&c, "echo", RequestKind::Websocket, None, |r| {
        r.url = url.clone();
        r.websocket.as_mut().unwrap().url = url.clone();
    });
    let (app, vcx) = open_app(cx, &c.dir);
    open(&app, vcx, &path);
    let ProtoView::Realtime(rt) = view(&app, vcx) else {
        panic!("a realtime view")
    };
    assert!(!app.read_with(vcx, |a, _| a.tabs[a.active].dirty));

    press_send(&app, vcx);
    wait_until(vcx, "connect", |c| {
        rt.read_with(c, |v, _| *v.state() == ConnState::Connected)
    });
    app.read_with(vcx, |a, cx| {
        let bar = a.active_proto().unwrap().view.bar(cx);
        assert_eq!(bar.action, "Disconnect");
        assert!(bar.busy);
    });
    rt.update(vcx, |v, cx| {
        v.set_body("hello tab", cx);
        v.send(cx);
    });
    let pane = rt.read_with(vcx, |v, _| v.log_pane().clone());
    wait_until(vcx, "echo", |c| {
        pane.read_with(c, |p, _| {
            p.log()
                .iter()
                .any(|l| l.dir == Dir::Received && l.body.contains("hello tab"))
        })
    });

    // Closing the tab ends the session.
    vcx.update(|window, a| app.update(a, |v, cx| v.close_tab(0, true, window, cx)));
    wait_until(vcx, "close", |c| {
        rt.read_with(c, |v, _| matches!(v.state(), ConnState::Closed(_)))
    });
    assert!(app.read_with(vcx, |a, _| a.tabs.is_empty()));
}

#[gpui::test]
async fn websocket_tab_runs_pre_and_post_response_scripts_into_the_tests_tab(
    cx: &mut TestAppContext,
) {
    let srv = ws::ws_echo();
    let c = Collection::new();
    let url = srv.ws_url();
    let path = item(&c, "scripted", RequestKind::Websocket, None, |r| {
        r.url = url.clone();
        r.websocket.as_mut().unwrap().url = url.clone();
        r.scripts.pre_request = Some(rigel_model::Script {
            lang: rigel_model::ScriptLang::Js,
            code: "pm.test('pre on connect', () => {});".into(),
        });
        r.scripts.tests = Some(rigel_model::Script {
            lang: rigel_model::ScriptLang::Js,
            code: "pm.test('got the echo', () => pm.expect(pm.response.json().messages.length).to.be.above(0));".into(),
        });
    });
    let (app, vcx) = open_app(cx, &c.dir);
    open(&app, vcx, &path);
    let ProtoView::Realtime(rt) = view(&app, vcx) else {
        panic!("a realtime view")
    };
    press_send(&app, vcx);
    wait_until(vcx, "connect", |c| {
        rt.read_with(c, |v, _| *v.state() == ConnState::Connected)
    });
    rt.update(vcx, |v, cx| {
        v.set_body("ping", cx);
        v.send(cx);
    });
    let tests = app.read_with(vcx, |a, _| a.active_proto().unwrap().tests.clone());
    wait_until(vcx, "post-response test", |c| {
        tests.read_with(c, |t, _| {
            t.results().iter().any(|r| r.name == "got the echo")
        })
    });
    let names: Vec<String> = tests.read_with(vcx, |t, _| {
        t.results().iter().map(|r| r.name.clone()).collect()
    });
    assert!(names.contains(&"pre on connect".to_owned()), "{names:?}");
    assert!(
        tests.read_with(vcx, |t, _| t
            .results()
            .iter()
            .all(|r| r.status == rigel_script::TestStatus::Passed)),
        "{names:?}"
    );
}

#[gpui::test]
async fn sse_tab_streams_into_the_response_pane(cx: &mut TestAppContext) {
    let srv = ws::sse();
    let c = Collection::new();
    let url = format!("{}/?count=3&every_ms=20", srv.http_url());
    let path = item(&c, "events", RequestKind::Sse, None, |r| {
        r.url = url.clone();
        r.websocket.as_mut().unwrap().url = url.clone();
    });
    let (app, vcx) = open_app(cx, &c.dir);
    open(&app, vcx, &path);
    press_send(&app, vcx);
    let ProtoView::Realtime(rt) = view(&app, vcx) else {
        panic!("a realtime view")
    };
    let pane = rt.read_with(vcx, |v, _| v.log_pane().clone());
    wait_until(vcx, "three events", |c| {
        pane.read_with(c, |p, _| {
            p.log().iter().filter(|l| l.dir == Dir::Received).count() >= 3
        })
    });
}

#[gpui::test]
async fn websocket_connect_failure_is_shown_in_the_status_strip(cx: &mut TestAppContext) {
    let c = Collection::new();
    let path = item(&c, "dead", RequestKind::Websocket, None, |r| {
        r.url = "ws://127.0.0.1:1".into();
        r.websocket.as_mut().unwrap().url = "ws://127.0.0.1:1".into();
    });
    let (app, vcx) = open_app(cx, &c.dir);
    open(&app, vcx, &path);
    press_send(&app, vcx);
    wait_until(vcx, "failure", |c| {
        app.read_with(c, |a, cx| {
            a.active_proto()
                .unwrap()
                .view
                .status(cx)
                .text
                .starts_with("Failed")
        })
    });
}

#[gpui::test]
async fn grpc_tab_invokes_the_saved_method(cx: &mut TestAppContext) {
    let g = GrpcServer::start(false);
    let c = Collection::new();
    let (addr, proto) = (g.addr.to_string(), g.proto.display().to_string());
    let path = item(&c, "unary", RequestKind::Grpc, None, |r| {
        r.grpc = Some(GrpcSpec {
            target: addr.clone(),
            proto: Some(proto.clone()),
            service: "test.Echo".into(),
            method: "Unary".into(),
            message: "{\"name\":\"bob\",\"n\":3}".into(),
            ..Default::default()
        });
    });
    let (app, vcx) = open_app(cx, &c.dir);
    open(&app, vcx, &path);
    let ProtoView::Grpc(gv) = view(&app, vcx) else {
        panic!("a gRPC view")
    };
    // One press loads the schema, picks the saved method and calls it.
    press_send(&app, vcx);
    let pane = gv.read_with(vcx, |v, _| v.log_pane().clone());
    wait_until(vcx, "reply", |c| {
        pane.read_with(c, |p, _| {
            p.log()
                .iter()
                .any(|l| l.dir == Dir::Received && l.body.contains("hello bob"))
        })
    });
}

#[gpui::test]
async fn cmd_s_round_trips_every_kind(cx: &mut TestAppContext) {
    let c = Collection::new();
    let kinds: Vec<(RequestKind, Option<Source>, &str)> = vec![
        (RequestKind::Websocket, None, "ws://edited.example/socket"),
        (RequestKind::Sse, None, "http://edited.example/events"),
        (RequestKind::Grpc, None, "edited.example:50051"),
        (RequestKind::Kafka, None, "edited-topic"),
        (RequestKind::Message, Some(Source::Redis), "edited:queue"),
    ];
    let paths: Vec<String> = kinds
        .iter()
        .enumerate()
        .map(|(i, (k, s, _))| item(&c, &format!("rt{i}"), *k, *s, |_| {}))
        .collect();
    let (app, vcx) = open_app(cx, &c.dir);
    for ((kind, _, target), path) in kinds.iter().zip(&paths) {
        open(&app, vcx, path);
        assert!(!dirty(&app, vcx), "{kind:?} opens clean");
        set_target(&app, vcx, target);
        assert!(
            dirty(&app, vcx),
            "{kind:?} shows the dirty dot after an edit"
        );
        press_save(&app, vcx);
        assert!(!dirty(&app, vcx), "{kind:?} is clean after saving");
        let text = read(&c, path);
        assert!(text.contains(target), "{kind:?}: {text}");
        // And it loads back as the same item.
        let back = rigel_workspace::load_request(&c.dir.join(path)).unwrap();
        assert_eq!(back.kind, *kind);
    }
}

#[gpui::test]
async fn cmd_s_saves_the_database_sql_and_connection(cx: &mut TestAppContext) {
    let c = Collection::new();
    c.file(
        "connections/databases/seed.toml",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    c.file(
        "connections/databases/other.toml",
        "kind = \"sqlite\"\ndatabase = \":memory:\"\n",
    );
    let path = item(&c, "query", RequestKind::Db, None, |r| {
        r.db = Some(DbSpec {
            connection: "seed".into(),
            sql: "SELECT 1".into(),
            params: Vec::new(),
        });
    });
    let (app, vcx) = open_app(cx, &c.dir);
    open(&app, vcx, &path);
    // The item's own connection and SQL are bound to the tab.
    let ProtoView::Db(db) = view(&app, vcx) else {
        panic!("a database view")
    };
    app.read_with(vcx, |a, cx| {
        let bar = a.active_proto().unwrap().view.bar(cx);
        assert_eq!(bar.target_text, "seed");
    });
    assert!(!dirty(&app, vcx));
    db.update(vcx, |v, cx| v.tab_set_sql("SELECT 2 AS n", cx));
    vcx.run_until_parked();
    assert!(dirty(&app, vcx));
    press_save(&app, vcx);
    let text = read(&c, &path);
    assert!(
        text.contains("SELECT 2 AS n") && text.contains("seed"),
        "{text}"
    );
    assert!(!dirty(&app, vcx));
}

#[gpui::test]
async fn database_tab_runs_its_query_into_the_response_grid(cx: &mut TestAppContext) {
    let c = Collection::new();
    let db_file = c.dir.join("seed.sqlite");
    c.file(
        "connections/databases/seed.toml",
        format!("kind = \"sqlite\"\ndatabase = '{}'\n", db_file.display()),
    );
    // Seed the file through the same code path the window uses.
    let ctx = crate::panels::database::conn::DbContext {
        root: c.dir.clone(),
        trusted: true,
        ..Default::default()
    };
    let cfg = rigel_db::ConnectionConfig::from_toml(&format!(
        "kind = \"sqlite\"\ndatabase = '{}'\n",
        db_file.display()
    ))
    .unwrap();
    crate::exec::runtime().block_on(async {
        let db = crate::panels::database::conn::open(
            &ctx,
            &cfg,
            true,
            false,
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .await
        .unwrap();
        db.execute(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT)",
            &[],
        )
        .await
        .unwrap();
        db.execute(
            "INSERT INTO users VALUES (1,'ada@x.io'),(2,'grace@x.io')",
            &[],
        )
        .await
        .unwrap();
        db.close().await.unwrap();
    });
    let path = item(&c, "users", RequestKind::Db, None, |r| {
        r.db = Some(DbSpec {
            connection: "seed".into(),
            sql: "SELECT id, email FROM users ORDER BY id".into(),
            params: Vec::new(),
        });
    });
    let (app, vcx) = open_app(cx, &c.dir);
    open(&app, vcx, &path);
    let ProtoView::Db(db) = view(&app, vcx) else {
        panic!("a database view")
    };
    wait_until(vcx, "connections", |c| {
        app.read_with(c, |a, cx| {
            !a.active_proto().unwrap().view.bar(cx).choices.is_empty()
        })
    });
    press_send(&app, vcx);
    wait_until(vcx, "rows", |c| {
        db.read_with(c, |v, _| v.e2e_rows().len() == 2 && !v.e2e_running())
    });
    app.read_with(vcx, |a, cx| {
        let s = a.active_proto().unwrap().view.status(cx);
        assert_eq!(s.text, "Done");
        assert!(s.stats.iter().any(|(k, v)| *k == "Rows" && v == "2"));
    });
}

#[gpui::test]
async fn picker_and_palette_create_tabs_not_sheets(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (app, vcx) = open_app(cx, &c.dir);
    // The type picker saves the item, starts the rename and opens its tab.
    app.update(vcx, |a, cx| a.show_type_picker(String::new(), cx));
    vcx.update(|window, a| {
        app.update(a, |v, cx| {
            v.pick_type(crate::panels::protocols::picker::Choice::Grpc, window, cx)
        })
    });
    vcx.run_until_parked();
    app.read_with(vcx, |a, _| {
        assert!(a.tools.open.is_none());
        assert_eq!(a.tabs.len(), 1);
        assert_eq!(a.tabs[0].method, "gRPC");
        assert!(a.tabs[0].src.is_some(), "the item exists on disk");
    });
    // Palette commands open a scratch tab of the kind.
    vcx.update(|window, a| {
        app.update(a, |v, cx| {
            v.new_scratch_kind(RequestKind::Kafka, None, window, cx)
        })
    });
    app.read_with(vcx, |a, _| {
        assert!(a.tools.open.is_none());
        assert_eq!(a.tabs.len(), 2);
        assert_eq!(a.tabs[1].method, "KAFKA");
        assert!(a.tabs[1].src.is_none() && a.tabs[1].dirty);
    });
}

/// Save all in the title bar saves every edited request at once and shows the count first.
#[gpui::test]
fn save_all_saves_every_edited_request(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    let a = c.request("a", "GET", "/a", "", "");
    let b = c.request("b", "GET", "/b", "", "");
    let (app, vcx) = open_app(cx, &c.dir);
    for (p, url) in [(&a, "http://x/a-edited"), (&b, "http://x/b-edited")] {
        let p2 = p.clone();
        vcx.update(|w, ac| app.update(ac, |v, cx| v.open_request(&p2, w, cx)));
        wait_until(vcx, "the tab", |c| {
            app.read_with(c, |v, _| {
                v.tabs.iter().any(|t| t.src.as_deref() == Some(&*p2))
            })
        });
        let input = app.read_with(vcx, |v, _| v.url_input.clone());
        let u = url.to_owned();
        vcx.update(|w, ac| input.update(ac, |s, cx| s.set_value(u, w, cx)));
        vcx.run_until_parked();
    }
    assert_eq!(app.read_with(vcx, |v, _| v.unsaved_count()), 2);
    vcx.update(|w, ac| app.update(ac, |v, cx| v.save_everything(w, cx)));
    vcx.run_until_parked();
    assert_eq!(app.read_with(vcx, |v, _| v.unsaved_count()), 0);
    assert!(read(&c, &a).contains("a-edited"), "{}", read(&c, &a));
    assert!(read(&c, &b).contains("b-edited"), "{}", read(&c, &b));
}
