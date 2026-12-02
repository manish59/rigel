//! Buffer, selections, undo/redo and find/replace.

use rigel_app_core::editor::*;

fn doc(s: &str) -> Document {
    let mut d = Document::new(s);
    d.set_manual_clock(0);
    d
}

fn text(d: &Document) -> String {
    d.buffer().to_text()
}

// ---- buffer ---------------------------------------------------------------

#[test]
fn conversions_and_lines() {
    let b = Buffer::from_str("héllo\nwörld\r\nlast");
    assert_eq!(b.len_lines(), 3);
    assert_eq!(b.len_chars(), 17);
    assert_eq!(b.len_bytes(), 19);
    assert_eq!(b.char_to_byte(2), 3);
    assert_eq!(b.byte_to_char(3), 2);
    assert_eq!(b.line_text(1), "wörld");
    assert_eq!(b.line_len_chars(1), 5);
    assert_eq!(b.line_start(2), 13);
    assert_eq!(b.position(8), Position { line: 1, col: 2 });
    assert_eq!(b.offset(Position { line: 1, col: 99 }), 11);
}

#[test]
fn lone_cr_is_not_a_line_break() {
    let b = Buffer::from_str("a\rb\nc");
    assert_eq!(b.len_lines(), 2);
}

#[test]
fn grapheme_and_word_motion() {
    let b = Buffer::from_str("e\u{301}x foo_bar, baz");
    assert_eq!(b.next_grapheme(0), 2); // e + combining acute
    assert_eq!(b.prev_grapheme(2), 0);
    let crlf = Buffer::from_str("a\r\nb");
    assert_eq!(crlf.next_grapheme(1), 3);
    assert_eq!(b.next_word(4), 11); // end of foo_bar
    assert_eq!(b.prev_word(11), 4);
    assert_eq!(b.word_at(6), 4..11);
}

#[test]
fn motions_with_goal_column() {
    let mut d = doc("abcdef\nab\nabcdef");
    d.move_cursors(Movement::LineEnd, false);
    d.move_cursors(Movement::Down, false);
    assert_eq!(d.selections().primary().head, 9); // clamped to short line
    d.move_cursors(Movement::Down, false);
    assert_eq!(d.selections().primary().head, 9 + 1 + 6); // goal col 6 restored
    d.move_cursors(Movement::DocStart, true);
    assert_eq!(d.selections().primary().start(), 0);
    assert_eq!(d.selections().primary().end(), 16);
    d.move_cursors(Movement::PageDown(10), false);
    assert_eq!(d.selections().primary().head, d.buffer().len_chars());
}

#[test]
fn multi_cursor_insert_and_undo_restores_selections() {
    let mut d = doc("a\nb\nc");
    d.set_selections(Selections::from_vec(vec![
        Selection::caret(1),
        Selection::caret(3),
        Selection::caret(5),
    ]));
    d.insert("!");
    assert_eq!(text(&d), "a!\nb!\nc!");
    assert_eq!(d.selections().len(), 3);
    assert_eq!(d.selections().all()[1].head, 5);
    d.insert("?");
    assert_eq!(text(&d), "a!?\nb!?\nc!?");
    assert!(d.undo());
    assert_eq!(text(&d), "a\nb\nc");
    assert_eq!(d.selections().len(), 3);
    assert_eq!(d.selections().all()[2].head, 5);
    assert!(d.redo());
    assert_eq!(text(&d), "a!?\nb!?\nc!?");
}

#[test]
fn overlapping_selections_merge() {
    let s = Selections::from_vec(vec![Selection::new(0, 5), Selection::new(3, 8)]);
    assert_eq!(s.len(), 1);
    assert_eq!((s.primary().start(), s.primary().end()), (0, 8));
}

// ---- undo -----------------------------------------------------------------

#[test]
fn typing_coalesces_within_500ms_only() {
    let mut d = doc("");
    for (i, c) in "hello".chars().enumerate() {
        d.set_manual_clock(i as u64 * 100);
        d.insert(&c.to_string());
    }
    assert_eq!(d.history().undo_len(), 1);
    d.set_manual_clock(400 + 501);
    d.insert("!");
    assert_eq!(d.history().undo_len(), 2);
    d.undo();
    assert_eq!(text(&d), "hello");
    d.undo();
    assert_eq!(text(&d), "");
    assert_eq!(d.selections().primary().head, 0);
    d.redo();
    d.redo();
    assert_eq!(text(&d), "hello!");
}

#[test]
fn cursor_movement_breaks_coalescing() {
    let mut d = doc("");
    d.insert("a");
    d.move_cursors(Movement::Left, false);
    d.move_cursors(Movement::Right, false);
    d.insert("b");
    assert_eq!(d.history().undo_len(), 2);
}

#[test]
fn paste_and_newline_are_single_steps() {
    let mut d = doc("");
    d.insert("a");
    d.insert("pasted text\nwith newline");
    d.insert("b");
    assert_eq!(d.history().undo_len(), 3);
    d.undo();
    d.undo();
    assert_eq!(text(&d), "a");
}

#[test]
fn undo_restores_selection_of_replaced_text() {
    let mut d = doc("hello world");
    d.set_selections(Selections::single(Selection::new(0, 5)));
    d.insert("bye");
    assert_eq!(text(&d), "bye world");
    d.undo();
    assert_eq!(text(&d), "hello world");
    let s = d.selections().primary();
    assert_eq!((s.start(), s.end()), (0, 5));
}

#[test]
fn edit_then_undo_restores_text_property() {
    // Deterministic pseudo-random edits; undoing everything restores the original.
    let original = "line one\nline two ünïcode\n\nline four";
    let mut d = doc(original);
    let mut seed = 12345u64;
    let mut next = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    for step in 0..200 {
        d.set_manual_clock(step * 1000);
        let n = d.buffer().len_chars();
        let a = next() % (n + 1);
        let b = (a + next() % 4).min(n);
        d.set_selections(Selections::single(Selection::new(a, b)));
        match next() % 3 {
            0 => d.insert("xé"),
            1 => d.delete_backward(),
            _ => d.delete_forward(),
        }
    }
    while d.undo() {}
    assert_eq!(text(&d), original);
}

#[test]
fn read_only_document_ignores_edits() {
    let mut d = Document::read_only("abc");
    d.insert("x");
    d.set_text("zzz");
    assert_eq!(text(&d), "abc");
}

#[test]
fn change_log_reports_lines() {
    let mut d = doc("a\nb");
    d.drain_changes();
    d.set_selections(Selections::single(Selection::caret(1)));
    d.insert("\n");
    let c = d.drain_changes();
    assert_eq!(c.len(), 1);
    assert_eq!((c[0].start_line, c[0].old_lines, c[0].new_lines), (0, 1, 2));
}

// ---- find / replace ---------------------------------------------------------

fn q(d: &Document, p: &str, o: FindOptions) -> FindQuery {
    d.find_query(p, o).unwrap()
}

#[test]
fn find_next_prev_wrap() {
    let mut d = doc("foo bar foo baz foo");
    let query = q(&d, "foo", FindOptions::default());
    assert_eq!(d.find_next(&query), Some(Match { start: 0, end: 3 }));
    assert_eq!(d.find_next(&query), Some(Match { start: 8, end: 11 }));
    assert_eq!(d.find_next(&query), Some(Match { start: 16, end: 19 }));
    assert_eq!(d.find_next(&query), Some(Match { start: 0, end: 3 })); // wrapped
    assert_eq!(d.find_prev(&query), Some(Match { start: 16, end: 19 })); // wrapped back
    assert_eq!(d.find_prev(&query), Some(Match { start: 8, end: 11 }));
}

#[test]
fn find_options() {
    let d = doc("Foo foo FOO food");
    let all = |p: &str, o: FindOptions| q(&d, p, o).first_matches(d.buffer(), 100).len();
    assert_eq!(all("foo", FindOptions::default()), 2);
    assert_eq!(
        all(
            "foo",
            FindOptions {
                match_case: false,
                ..Default::default()
            }
        ),
        4
    );
    assert_eq!(
        all(
            "foo",
            FindOptions {
                match_case: false,
                whole_word: true,
                ..Default::default()
            }
        ),
        3
    );
    assert_eq!(
        all(
            r"fo+d?",
            FindOptions {
                regex: true,
                ..Default::default()
            }
        ),
        2
    );
}

#[test]
fn invalid_regex_is_an_error_not_a_panic() {
    let d = doc("x");
    let r = d.find_query(
        "(unclosed",
        FindOptions {
            regex: true,
            ..Default::default()
        },
    );
    assert!(matches!(r, Err(FindError::InvalidRegex(_))));
    assert_eq!(
        d.find_query("", FindOptions::default()).unwrap_err(),
        FindError::EmptyPattern
    );
}

#[test]
fn regex_replace_all_with_capture_groups_one_undo_step() {
    let mut d = doc("a=1\nb=22\nc=333");
    let query = q(
        &d,
        r"(\w)=(\d+)",
        FindOptions {
            regex: true,
            ..Default::default()
        },
    );
    let n = d.replace_all(&query, "$2:$1");
    assert_eq!(n, 3);
    assert_eq!(text(&d), "1:a\n22:b\n333:c");
    assert_eq!(d.history().undo_len(), 1);
    d.undo();
    assert_eq!(text(&d), "a=1\nb=22\nc=333");
}

#[test]
fn literal_replacement_does_not_expand_dollar() {
    let mut d = doc("a a");
    let query = q(&d, "a", FindOptions::default());
    d.replace_all(&query, "$1");
    assert_eq!(text(&d), "$1 $1");
}

#[test]
fn replace_all_in_selection_only() {
    let mut d = doc("aa aa aa");
    d.set_selections(Selections::single(Selection::new(3, 5)));
    let query = q(
        &d,
        "a",
        FindOptions {
            in_selection: true,
            ..Default::default()
        },
    );
    assert_eq!(d.replace_all(&query, "b"), 2);
    assert_eq!(text(&d), "aa bb aa");
}

#[test]
fn find_in_selection_is_frozen_while_stepping() {
    let mut d = doc("a a a a a");
    d.set_selections(Selections::single(Selection::new(2, 7)));
    let query = q(
        &d,
        "a",
        FindOptions {
            in_selection: true,
            ..Default::default()
        },
    );
    let mut seen = Vec::new();
    for _ in 0..5 {
        seen.push(d.find_next(&query).unwrap().start);
    }
    assert_eq!(seen, vec![2, 4, 6, 2, 4]);
}

#[test]
fn replace_next_steps_through_matches() {
    let mut d = doc("x1 x2 x3");
    let query = q(&d, "x", FindOptions::default());
    d.find_next(&query);
    assert!(d.replace_next(&query, "yy"));
    assert_eq!(text(&d), "yy1 x2 x3");
    assert!(d.replace_next(&query, "yy"));
    assert!(d.replace_next(&query, "yy"));
    assert_eq!(text(&d), "yy1 yy2 yy3");
}

#[test]
fn matches_across_window_boundaries() {
    // Matches straddling 256 KiB windows must be found exactly once.
    let unit = "abcdefghij"; // 10 bytes
    let body = unit.repeat(80_000); // 800 KB
    let d = doc(&body);
    let query = q(&d, "jabc", FindOptions::default());
    let got = query.first_matches(d.buffer(), 1_000_000);
    assert_eq!(got.len(), 79_999);
    assert_eq!(got[0].start, 9);
    let mut cur = query.cursor(d.buffer());
    assert_eq!(cur.finish(d.buffer()).unwrap(), 79_999);
}

#[test]
fn find_cursor_counts_incrementally_and_detects_stale() {
    let mut d = doc(&"needle ".repeat(100_000));
    let query = q(&d, "needle", FindOptions::default());
    let mut cur = query.cursor(d.buffer());
    let mut firsts = Vec::new();
    cur.advance(d.buffer(), 1, Some(10), Some(&mut firsts))
        .unwrap();
    assert_eq!(firsts.len(), 10);
    assert!(!cur.is_done());
    let mut steps = 0;
    while !cur.is_done() {
        cur.advance(d.buffer(), 64 * 1024, None, None).unwrap();
        steps += 1;
    }
    assert!(steps > 1, "counting should be chunked");
    assert_eq!(cur.count(), 100_000);
    d.insert("x");
    assert_eq!(
        cur.advance(d.buffer(), 10, None, None),
        Err(FindError::Stale)
    );
}

#[test]
fn unicode_matches_report_char_offsets() {
    let d = doc("日本語 日本");
    let query = q(&d, "日本", FindOptions::default());
    let m = query.first_matches(d.buffer(), 10);
    assert_eq!(
        m,
        vec![Match { start: 0, end: 2 }, Match { start: 4, end: 6 }]
    );
}

#[test]
fn empty_regex_matches_do_not_loop() {
    let mut d = doc("ab\ncd");
    let query = q(
        &d,
        "^",
        FindOptions {
            regex: true,
            ..Default::default()
        },
    );
    assert_eq!(d.replace_all(&query, "> "), 2);
    assert_eq!(text(&d), "> ab\n> cd");
}
