//! Views and styling.

use std::fmt::Write;

use iced::font::Weight;
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::text::{LineHeight, Span, Wrapping};
use iced::widget::{
    Space, button, column, container, mouse_area, pick_list, responsive, rich_text, row,
    scrollable, span, text, text_input,
};
use iced::{
    Background, Border, Color, Element, Font, Length, Padding, Pixels, Theme, alignment, theme,
};
use rigel_model::{Folder, Item};

use crate::doc::{Doc, Tok, tokenize};
use crate::{App, LINE_H, Msg, Resp, Response, TAB_STRIP, Tab};

const fn rgb(hex: u32) -> Color {
    Color::from_rgb(
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
    )
}

const BG: Color = rgb(0x0d0f13);
const PANEL: Color = rgb(0x12151a);
const SURFACE: Color = rgb(0x181c23);
const HOVER: Color = rgb(0x1f242d);
const BORDER: Color = rgb(0x262b35);
const TEXT: Color = rgb(0xd8dce4);
const MUTED: Color = rgb(0x7b8494);
const DIM: Color = rgb(0x4d5565);
const ACCENT: Color = rgb(0x7c8cff);

const MONO: Font = Font::MONOSPACE;
const BOLD: Font = Font {
    weight: Weight::Bold,
    ..Font::DEFAULT
};
const SEMI: Font = Font {
    weight: Weight::Semibold,
    ..Font::DEFAULT
};

const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// The application theme.
pub fn theme() -> Theme {
    Theme::custom(
        "Rigel".to_string(),
        theme::Palette {
            background: BG,
            text: TEXT,
            primary: ACCENT,
            success: rgb(0x4ec9a0),
            warning: rgb(0xe6b450),
            danger: rgb(0xf06c6c),
        },
    )
}

fn method_color(m: &str) -> Color {
    match m {
        "GET" => rgb(0x4ec9a0),
        "POST" => rgb(0xe6b450),
        "PUT" => rgb(0x5aa9ff),
        "PATCH" => rgb(0xb98cf0),
        "DELETE" => rgb(0xf06c6c),
        _ => MUTED,
    }
}

fn status_color(s: u16) -> Color {
    match s {
        200..=299 => rgb(0x4ec9a0),
        300..=399 => rgb(0x5aa9ff),
        400..=499 => rgb(0xe6b450),
        _ => rgb(0xf06c6c),
    }
}

fn tok_color(t: Tok) -> Color {
    match t {
        Tok::Key => rgb(0x8fb4ff),
        Tok::Str => rgb(0xa5d6a7),
        Tok::Num => rgb(0xf2b880),
        Tok::Lit => rgb(0xc792ea),
        Tok::Punct => rgb(0x6b7385),
        Tok::Plain => TEXT,
    }
}

fn human_size(b: usize) -> String {
    let b = b as f64;
    if b < 1024.0 {
        format!("{b:.0} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.1} KB", b / 1024.0)
    } else {
        format!("{:.1} MB", b / 1024.0 / 1024.0)
    }
}

fn boxed(bg: Color, border: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: border,
            width: if border == Color::TRANSPARENT {
                0.0
            } else {
                1.0
            },
            radius: radius.into(),
        },
        ..Default::default()
    }
}

fn flat(active: bool, accent: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match (active, status) {
            (true, _) => Some(Background::Color(Color { a: 0.14, ..accent })),
            (_, button::Status::Hovered | button::Status::Pressed) => {
                Some(Background::Color(HOVER))
            }
            _ => None,
        };
        button::Style {
            background: bg,
            text_color: TEXT,
            border: Border {
                radius: 6.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

/// Build the whole window.
pub fn view(app: &App) -> Element<'_, Msg> {
    let main: Element<'_, Msg> = match app.active_tab() {
        Some(tab) => column![tab_strip(app), request_bar(tab), response_panel(tab)].into(),
        None => column![
            tab_strip(app),
            container(
                column![
                    text("No request open").size(18).color(TEXT).font(SEMI),
                    text("Pick a request from the sidebar to get started.")
                        .size(13)
                        .color(MUTED),
                ]
                .spacing(6)
                .align_x(alignment::Horizontal::Center)
            )
            .center(Length::Fill)
        ]
        .into(),
    };
    container(row![
        container(sidebar(app))
            .width(264)
            .height(Length::Fill)
            .style(|_| boxed(PANEL, Color::TRANSPARENT, 0.0)),
        Space::new().width(1).height(Length::Fill),
        container(main)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| boxed(BG, Color::TRANSPARENT, 0.0)),
    ])
    .style(|_| container::Style {
        background: Some(Background::Color(BORDER)),
        ..Default::default()
    })
    .into()
}

fn sidebar(app: &App) -> Element<'_, Msg> {
    let header = container(
        row![
            container(text("R").size(14).font(BOLD).color(Color::WHITE))
                .center_x(24)
                .center_y(24)
                .style(|_| boxed(ACCENT, Color::TRANSPARENT, 7.0)),
            text("Rigel").size(16).font(BOLD).color(TEXT),
        ]
        .spacing(10)
        .align_y(alignment::Vertical::Center),
    )
    .padding(Padding::new(14.0).bottom(10.0));

    let mut rows: Vec<Element<'_, Msg>> = Vec::new();
    rows.push(
        container(
            text(app.collection.meta.name.to_uppercase())
                .size(10.5)
                .font(BOLD)
                .color(DIM)
                .shaping(text::Shaping::Basic),
        )
        .padding(Padding::new(6.0).left(10.0))
        .into(),
    );
    tree(app, &app.collection.root, 0, &mut rows);
    column![
        header,
        scrollable(
            column(rows)
                .spacing(1)
                .padding(Padding::new(0.0).left(8.0).right(8.0))
        )
        .direction(thin_v())
        .height(Length::Fill)
    ]
    .into()
}

fn thin_v() -> Direction {
    Direction::Vertical(Scrollbar::new().width(5).scroller_width(5))
}

fn tree<'a>(app: &'a App, folder: &'a Folder, depth: usize, out: &mut Vec<Element<'a, Msg>>) {
    let active_path = app.active_tab().map(|t| t.path.as_str());
    for item in &folder.items {
        let indent = Space::new().width(depth as f32 * 14.0);
        match item {
            Item::Folder(f) => {
                let open = !app.collapsed.contains(&f.path);
                out.push(
                    button(
                        row![
                            indent,
                            text(if open { "▾" } else { "▸" })
                                .size(11)
                                .color(MUTED)
                                .width(12),
                            text(&f.name).size(13).font(SEMI).color(TEXT),
                        ]
                        .spacing(6)
                        .align_y(alignment::Vertical::Center),
                    )
                    .width(Length::Fill)
                    .padding([6, 8])
                    .style(flat(false, ACCENT))
                    .on_press(Msg::ToggleFolder(f.path.clone()))
                    .into(),
                );
                if open {
                    tree(app, f, depth + 1, out);
                }
            }
            Item::Request(r) => {
                let m = r.request.method.to_uppercase();
                let color = method_color(&m);
                out.push(
                    button(
                        row![
                            indent,
                            text(short_method(&m))
                                .size(10)
                                .font(BOLD)
                                .color(color)
                                .width(34),
                            text(&r.request.name).size(13).color(TEXT),
                        ]
                        .spacing(6)
                        .align_y(alignment::Vertical::Center),
                    )
                    .width(Length::Fill)
                    .padding([5, 8])
                    .style(flat(active_path == Some(r.path.as_str()), ACCENT))
                    .on_press(Msg::OpenRequest(r.path.clone()))
                    .into(),
                );
            }
        }
    }
}

fn short_method(m: &str) -> String {
    match m {
        "DELETE" => "DEL".into(),
        "OPTIONS" => "OPT".into(),
        "PATCH" => "PAT".into(),
        other => other.to_owned(),
    }
}

fn tab_strip(app: &App) -> Element<'_, Msg> {
    let tabs = app.tabs.iter().map(|t| {
        let active = Some(t.id) == app.active;
        let m = t.method.as_str();
        let name: String = t.name.chars().take(24).collect();
        let body = row![
            text(short_method(m))
                .size(10)
                .font(BOLD)
                .color(method_color(m)),
            text(name)
                .size(12.5)
                .color(if active { TEXT } else { MUTED }),
            button(text("×").size(14).color(MUTED))
                .padding([0, 5])
                .style(flat(false, ACCENT))
                .on_press(Msg::CloseTab(t.id)),
        ]
        .spacing(7)
        .align_y(alignment::Vertical::Center);
        button(body)
            .padding(Padding::new(6.0).left(10.0).right(4.0))
            .style(flat(active, ACCENT))
            .on_press(Msg::SelectTab(t.id))
            .into()
    });
    container(
        scrollable(row(tabs).spacing(3).padding([6, 8]))
            .id(TAB_STRIP)
            .direction(Direction::Horizontal(
                Scrollbar::new().width(3).scroller_width(3),
            ))
            .width(Length::Fill),
    )
    .height(46)
    .style(|_| boxed(PANEL, Color::TRANSPARENT, 0.0))
    .into()
}

fn request_bar(tab: &Tab) -> Element<'_, Msg> {
    let color = method_color(&tab.method);
    let methods = pick_list(METHODS, METHODS.iter().find(|m| **m == tab.method), |m| {
        Msg::Method(m.to_owned())
    })
    .width(104)
    .padding([9, 12])
    .text_size(13.0)
    .style(move |theme, status| {
        let mut s = pick_list::default(theme, status);
        s.background = Background::Color(SURFACE);
        s.text_color = color;
        s.handle_color = MUTED;
        s.border = Border {
            color: BORDER,
            width: 1.0,
            radius: 8.0.into(),
        };
        s
    })
    .menu_style(|theme| {
        let mut s = iced::overlay::menu::default(theme);
        s.background = Background::Color(SURFACE);
        s.border = Border {
            color: BORDER,
            width: 1.0,
            radius: 8.0.into(),
        };
        s.text_color = TEXT;
        s.selected_background = Background::Color(HOVER);
        s.selected_text_color = ACCENT;
        s
    });

    let url = text_input("Enter request URL", &tab.url)
        .on_input(Msg::Url)
        .on_submit(Msg::Send)
        .padding([9, 12])
        .size(13.5)
        .font(MONO)
        .style(|theme, status| {
            let mut s = text_input::default(theme, status);
            s.background = Background::Color(SURFACE);
            s.value = TEXT;
            s.placeholder = DIM;
            s.selection = Color { a: 0.35, ..ACCENT };
            s.border = Border {
                color: if matches!(status, text_input::Status::Focused { .. }) {
                    ACCENT
                } else {
                    BORDER
                },
                width: 1.0,
                radius: 8.0.into(),
            };
            s
        });

    let sending = matches!(tab.resp, Resp::Sending);
    let send = button(
        text(if sending { "Sending…" } else { "Send" })
            .size(13.5)
            .font(SEMI)
            .color(Color::WHITE)
            .align_x(alignment::Horizontal::Center)
            .width(Length::Fill),
    )
    .width(96)
    .padding([9, 14])
    .on_press_maybe((!sending).then_some(Msg::Send))
    .style(|_, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered => rgb(0x91a0ff),
            button::Status::Disabled => rgb(0x4a5391),
            _ => ACCENT,
        })),
        text_color: Color::WHITE,
        border: Border {
            radius: 8.0.into(),
            ..Default::default()
        },
        ..Default::default()
    });

    container(
        row![methods, url, send]
            .spacing(8)
            .align_y(alignment::Vertical::Center),
    )
    .padding(Padding::new(12.0).left(14.0).right(14.0))
    .width(Length::Fill)
    .style(|_| container::Style {
        background: Some(Background::Color(BG)),
        border: Border {
            color: BORDER,
            width: 0.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    })
    .into()
}

fn pill<'a>(label: String, color: Color) -> Element<'a, Msg> {
    container(text(label).size(12).font(BOLD).color(color))
        .padding([3, 9])
        .style(move |_| boxed(Color { a: 0.14, ..color }, Color::TRANSPARENT, 6.0))
        .into()
}

fn seg_button<'a>(label: &'a str, active: bool, msg: Msg) -> Element<'a, Msg> {
    button(
        text(label)
            .size(12)
            .font(SEMI)
            .color(if active { TEXT } else { MUTED }),
    )
    .padding([4, 10])
    .style(flat(active, ACCENT))
    .on_press(msg)
    .into()
}

fn response_panel(tab: &Tab) -> Element<'_, Msg> {
    let body: Element<'_, Msg> = match &tab.resp {
        Resp::Empty => center_note(
            "Ready",
            "Press Send (or Cmd/Ctrl+Enter) to run this request.",
        ),
        Resp::Sending => center_note("Sending request…", "Waiting for the response."),
        Resp::Error(e) => container(
            column![
                text("Request failed")
                    .size(15)
                    .font(SEMI)
                    .color(rgb(0xf06c6c)),
                text(e).size(13).font(MONO).color(TEXT),
            ]
            .spacing(8),
        )
        .padding(16)
        .into(),
        Resp::Done(r) => {
            let status = row![
                pill(
                    format!("{} {}", r.status, r.status_text),
                    status_color(r.status)
                ),
                text(human_size(r.size)).size(12.5).color(MUTED),
                text("·").color(DIM),
                text(format!("{} ms", r.time_ms)).size(12.5).color(MUTED),
                text("·").color(DIM),
                text(format!("{} lines", r.doc.line_count()))
                    .size(12.5)
                    .color(MUTED),
                Space::new().width(Length::Fill),
                seg_button("Body", !tab.show_headers, Msg::ShowHeaders(false)),
                seg_button("Headers", tab.show_headers, Msg::ShowHeaders(true)),
            ]
            .spacing(10)
            .align_y(alignment::Vertical::Center);
            let content = if tab.show_headers {
                headers_view(r)
            } else {
                viewer(&r.doc, tab.scroll)
            };
            column![
                container(status).padding([8, 14]).width(Length::Fill),
                container(content)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .clip(true)
                    .style(|_| boxed(rgb(0x0b0d10), BORDER, 0.0)),
            ]
            .into()
        }
    };
    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn center_note<'a>(title: &'a str, sub: &'a str) -> Element<'a, Msg> {
    container(
        column![
            text(title).size(16).font(SEMI).color(TEXT),
            text(sub).size(13).color(MUTED)
        ]
        .spacing(6)
        .align_x(alignment::Horizontal::Center),
    )
    .center(Length::Fill)
    .into()
}

fn headers_view(r: &Response) -> Element<'_, Msg> {
    let rows = r.headers.iter().map(|(k, v)| {
        row![
            text(k)
                .size(12.5)
                .font(MONO)
                .color(rgb(0x8fb4ff))
                .width(220),
            text(v).size(12.5).font(MONO).color(TEXT),
        ]
        .spacing(12)
        .into()
    });
    scrollable(column(rows).spacing(6).padding(14))
        .direction(thin_v())
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// The virtualized, line-numbered body viewer: only visible lines are laid out.
fn viewer(doc: &Doc, scroll: usize) -> Element<'_, Msg> {
    let view = responsive(move |size| {
        let total = doc.line_count();
        let visible = (size.height / LINE_H).ceil() as usize + 1;
        let start = scroll.min(total.saturating_sub(1));
        let end = (start + visible).min(total);
        let digits = total.to_string().len().max(3);

        let mut gutter = String::with_capacity((end - start) * (digits + 1));
        let mut spans: Vec<Span<'_, (), Font>> = Vec::with_capacity((end - start) * 6);
        let mut toks = Vec::with_capacity(32);
        for i in start..end {
            let _ = writeln!(gutter, "{}", i + 1);
            let line = doc.line(i);
            toks.clear();
            tokenize(line, &mut toks);
            for (range, tok) in &toks {
                spans.push(span(&line[range.clone()]).color(tok_color(*tok)));
            }
            spans.push(span("\n"));
        }

        let lh = LineHeight::Absolute(Pixels(LINE_H));
        let gutter_w = digits as f32 * 8.2 + 22.0;
        let nums = text(gutter)
            .font(MONO)
            .size(12.5)
            .line_height(lh)
            .color(DIM)
            .align_x(alignment::Horizontal::Right)
            .width(gutter_w);
        let code = rich_text::<(), Msg, Theme, iced::Renderer>(spans)
            .font(MONO)
            .size(13)
            .line_height(lh)
            .wrapping(Wrapping::None)
            .width(Length::Fill);

        // Scrollbar thumb: proportional position and size.
        let frac_top = start as f32 / total.max(1) as f32;
        let frac_len = (visible as f32 / total.max(1) as f32).clamp(0.01, 1.0);
        let top = ((frac_top * 10_000.0) as u16).max(1);
        let len = ((frac_len * 10_000.0) as u16).max(40);
        let rest = 10_000u16.saturating_sub(top).max(1);
        let thumb = column![
            Space::new().height(Length::FillPortion(top)),
            container(Space::new())
                .width(Length::Fill)
                .height(Length::FillPortion(len))
                .style(|_| boxed(Color { a: 0.35, ..MUTED }, Color::TRANSPARENT, 3.0)),
            Space::new().height(Length::FillPortion(rest)),
        ]
        .width(6)
        .height(Length::Fill);

        row![
            container(nums).padding(Padding::new(8.0).right(12.0)),
            container(code)
                .padding(Padding::new(8.0).left(0.0))
                .width(Length::Fill),
            container(thumb).padding([4, 3]).height(Length::Fill),
        ]
        .into()
    });
    mouse_area(view).on_scroll(Msg::Scroll).into()
}
