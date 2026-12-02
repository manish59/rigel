use rigel_app_core::state::settings::{EDITOR_ZOOM_STEPS, UI_SCALE_STEPS};
use rigel_app_core::state::{
    History, HistoryQuery, Indent, ResponseMeta, Settings, Source, StatusFilter, Theme, Zoom,
};
use rigel_model::Request;

#[test]
fn editor_zoom_steps_clamp_and_reset() {
    let mut z = Zoom::default();
    for _ in 0..30 {
        z.editor_in();
    }
    assert_eq!(z.editor_percent, 300);
    for _ in 0..30 {
        z.editor_out();
    }
    assert_eq!(z.editor_percent, 50);
    z.editor_in();
    assert_eq!(z.editor_percent, 60);
    z.editor_reset();
    assert_eq!(z.editor_percent, 100);
    assert_eq!(z.ui_percent, 100, "ui scale is independent");
}

#[test]
fn ui_scale_steps_clamp_and_are_independent() {
    let mut z = Zoom::default();
    for _ in 0..20 {
        z.ui_in();
    }
    assert_eq!(z.ui_percent, 200);
    for _ in 0..20 {
        z.ui_out();
    }
    assert_eq!(z.ui_percent, 75);
    assert_eq!(z.editor_percent, 100);
    z.ui_reset();
    assert_eq!(z.ui_factor(), 1.0);
    assert!(EDITOR_ZOOM_STEPS.windows(2).all(|w| w[0] < w[1]));
    assert!(UI_SCALE_STEPS.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(
        (EDITOR_ZOOM_STEPS[0], *EDITOR_ZOOM_STEPS.last().unwrap()),
        (50, 300)
    );
    assert_eq!(
        (UI_SCALE_STEPS[0], *UI_SCALE_STEPS.last().unwrap()),
        (75, 200)
    );
}

#[test]
fn off_step_values_snap_to_nearest_then_move() {
    let mut z = Zoom {
        editor_percent: 118,
        ui_percent: 100,
    };
    z.editor_in();
    assert_eq!(z.editor_percent, 150, "118 snaps to 125 then steps up");
    let mut z = Zoom {
        editor_percent: 100,
        ui_percent: 100,
    };
    z.editor_in();
    z.editor_out();
    assert_eq!(z.editor_percent, 100, "in then out returns");
}

#[test]
fn font_size_scales_with_zoom() {
    let mut s = Settings::default();
    s.zoom.editor_percent = 150;
    assert_eq!(s.effective_font_px(), 19.5);
}

#[test]
fn defaults_round_trip_through_toml() {
    let s = Settings::default();
    let text = s.to_toml().unwrap();
    assert_eq!(Settings::from_toml(&text).unwrap(), s);
}

#[test]
fn full_settings_round_trip() {
    let mut s = Settings::default();
    s.zoom.editor_percent = 125;
    s.zoom.ui_percent = 150;
    s.editor.indent = Indent::Tab;
    s.editor.font_family = "JetBrains Mono".into();
    s.editor.font_size = 14.0;
    s.appearance.theme = Theme::Dark;
    s.appearance.high_contrast = true;
    s.network.proxy = Some("http://p:8080".into());
    s.network.verify_tls = false;
    s.network.timeout_ms = 5000;
    s.keybindings
        .insert("request.send".into(), vec!["mod+r".into()]);
    let back = Settings::from_toml(&s.to_toml().unwrap()).unwrap();
    assert_eq!(back, s);
    assert_eq!(back.indent_unit(), "\t");
}

#[test]
fn unknown_keys_are_preserved_at_every_level() {
    let text = r##"
future_top = "hello"

[zoom]
editor_percent = 150

[editor]
font_size = 12
ligatures = true

[appearance]
theme = "light"
accent = "#ff00aa"

[network]
timeout_ms = 1000
http3 = { enabled = true }

[experimental]
flag = 1
"##;
    let s = Settings::from_toml(text).unwrap();
    assert_eq!(s.editor.font_size, 12.0);
    assert_eq!(s.appearance.theme, Theme::Light);
    let out = s.to_toml().unwrap();
    let v: toml::Value = toml::from_str(&out).unwrap();
    assert_eq!(v["future_top"].as_str(), Some("hello"));
    assert_eq!(v["editor"]["ligatures"].as_bool(), Some(true));
    assert_eq!(v["appearance"]["accent"].as_str(), Some("#ff00aa"));
    assert_eq!(v["network"]["http3"]["enabled"].as_bool(), Some(true));
    assert_eq!(v["experimental"]["flag"].as_integer(), Some(1));
    // And a second round trip is stable.
    assert_eq!(Settings::from_toml(&out).unwrap(), s);
}

#[test]
fn partial_and_invalid_input() {
    let s = Settings::from_toml("").unwrap();
    assert_eq!(s, Settings::default());
    let s = Settings::from_toml(
        "[zoom]\neditor_percent = 9999\nui_percent = 1\n[editor]\nfont_size = 500",
    )
    .unwrap();
    assert_eq!(
        (s.zoom.editor_percent, s.zoom.ui_percent),
        (300, 75),
        "out-of-range values are clamped"
    );
    assert_eq!(s.editor.font_size, 72.0);
    assert!(Settings::from_toml("[zoom\n").is_err());
    assert!(Settings::from_toml("[appearance]\ntheme = \"neon\"").is_err());
}

fn push(
    h: &mut History,
    at: u64,
    method: &str,
    url: &str,
    status: Option<u16>,
    src: Source,
) -> u64 {
    let req = Request::new(format!("req {at}"), method, url);
    let resp = status.map(|s| ResponseMeta {
        status: s,
        status_text: if s == 200 {
            "OK".into()
        } else {
            "Not Found".into()
        },
        size_bytes: 10,
        time_ms: 5,
    });
    let err = status.is_none().then(|| "connection refused".to_owned());
    h.push(at, src, req, url.to_owned(), resp, err)
}

#[test]
fn history_is_bounded_and_ordered() {
    let mut h = History::new(3);
    let ids: Vec<u64> = (0..5)
        .map(|i| {
            push(
                &mut h,
                i,
                "GET",
                &format!("https://x/{i}"),
                Some(200),
                Source::User,
            )
        })
        .collect();
    assert_eq!(h.len(), 3);
    assert!(h.get(ids[0]).is_none() && h.get(ids[1]).is_none());
    assert_eq!(h.get(ids[4]).unwrap().at_ms, 4);
    let urls: Vec<_> = h.iter_newest().map(|e| e.url.clone()).collect();
    assert_eq!(urls, ["https://x/4", "https://x/3", "https://x/2"]);
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn history_search() {
    let mut h = History::new(100);
    push(
        &mut h,
        1,
        "GET",
        "https://api.example.com/users",
        Some(200),
        Source::User,
    );
    push(
        &mut h,
        2,
        "POST",
        "https://api.example.com/users",
        Some(404),
        Source::Runner,
    );
    push(
        &mut h,
        3,
        "GET",
        "https://other.dev/health",
        None,
        Source::Agent("Claude".into()),
    );
    push(
        &mut h,
        4,
        "DELETE",
        "https://api.example.com/users/9",
        Some(404),
        Source::Agent("Bot".into()),
    );
    let at = |v: Vec<&rigel_app_core::state::HistoryEntry>| {
        v.iter().map(|e| e.at_ms).collect::<Vec<_>>()
    };
    assert_eq!(at(h.search_str("")), [4, 3, 2, 1]);
    assert_eq!(at(h.search_str("users")), [4, 2, 1]);
    assert_eq!(at(h.search_str("USERS 404")), [4, 2]);
    assert_eq!(at(h.search_str("method:post")), [2]);
    assert_eq!(at(h.search_str("status:404")), [4, 2]);
    assert_eq!(at(h.search_str("status:2xx")), [1]);
    assert_eq!(at(h.search_str("status:failed")), [3]);
    assert_eq!(at(h.search_str("source:agent")), [4, 3]);
    assert_eq!(at(h.search_str("source:claude")), [3]);
    assert_eq!(
        at(h.search_str("source:runner method:post status:4xx")),
        [2]
    );
    assert_eq!(at(h.search_str("refused")), [3], "error text is searchable");
    assert_eq!(at(h.search_str("bot")), [4], "agent name is searchable");
    assert!(h.search_str("nomatch").is_empty());
    let q = HistoryQuery {
        status: Some(StatusFilter::Exact(200)),
        ..Default::default()
    };
    assert_eq!(at(h.search(&q)), [1]);
}

#[test]
fn history_query_parsing() {
    let q = HistoryQuery::parse("login Method:Get status:5xx source:user http://x");
    assert_eq!(q.method.as_deref(), Some("GET"));
    assert_eq!(q.status, Some(StatusFilter::Class(5)));
    assert_eq!(q.source.as_deref(), Some("user"));
    assert_eq!(q.terms, ["login", "http://x"]);
}
