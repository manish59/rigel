//! Pure scroll maths shared by the code editor and the response viewer: thumb sizing that
//! never panics (issues #26/#29) and the wheel-delta decision for horizontal scrolling (#27).

/// Smallest wheel delta (px) that counts as a deliberate horizontal scroll.
const WHEEL_DEADZONE: f32 = 0.5;

/// Length of a scroll thumb for a `view`-long window onto `content`, at least `min` and never
/// more than `view`. Total: NaN, infinite, zero and negative inputs give a finite value in
/// `0..=view` (or 0 when `view` itself is unusable) instead of panicking like `f32::clamp`.
pub fn thumb_len(view: f32, content: f32, min: f32) -> f32 {
    if !view.is_finite() || view <= 0.0 {
        return 0.0;
    }
    let ratio = if content.is_finite() && content > 0.0 {
        view / content * view
    } else if content.is_infinite() && content > 0.0 {
        0.0
    } else {
        view
    };
    let min = if min.is_finite() { min.max(0.0) } else { 0.0 };
    let len = if ratio.is_finite() { ratio } else { view };
    len.max(min).min(view)
}

/// Fraction (0..=1) of the way through `0..=range` that `pos` is; 0 for a degenerate range.
pub fn scroll_fraction(pos: f32, range: f32) -> f32 {
    if !pos.is_finite() || !range.is_finite() || range <= 0.0 {
        return 0.0;
    }
    (pos / range).clamp(0.0, 1.0)
}

/// Offset of a thumb of length `thumb` along a `view`-long track, for a scroll position
/// `pos` out of `range` scrollable pixels.
pub fn thumb_offset(pos: f32, range: f32, view: f32, thumb: f32) -> f32 {
    let travel = (view - thumb).max(0.0);
    if !travel.is_finite() {
        return 0.0;
    }
    scroll_fraction(pos, range) * travel
}

/// How far a wheel event should scroll horizontally (px; subtract it from the offset), or
/// `None` when the event is not a horizontal scroll. A trackpad gesture counts when its
/// horizontal part dominates; Shift plus a vertical wheel (classic mouse) scrolls sideways.
pub fn wheel_horizontal(dx: f32, dy: f32, shift: bool) -> Option<f32> {
    if !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    if dx.abs() > WHEEL_DEADZONE && dx.abs() >= dy.abs() {
        return Some(dx);
    }
    // Platforms normally deliver Shift+wheel as a sideways delta already (handled above); this
    // is a harmless fallback for any that keep it vertical.
    if shift && dy.abs() > WHEEL_DEADZONE && dx.abs() < dy.abs() {
        return Some(dy);
    }
    None
}

/// Makes a uniform list scroll only on its own (vertical) axis. Without this gpui turns a
/// sideways-only wheel delta (a trackpad swipe, or Shift+wheel, which platforms deliver as
/// sideways) into a vertical scroll, so the text would move both ways at once.
pub fn vertical_only(mut list: gpui::UniformList) -> gpui::UniformList {
    use gpui::Styled as _;
    list.style().restrict_scroll_to_axis = Some(true);
    list
}

/// The horizontal offset after scrolling by `amount`, kept in `0..=max` (and finite).
pub fn scrolled_h_off(h_off: f32, amount: f32, max: f32) -> f32 {
    let max = if max.is_finite() { max.max(0.0) } else { 0.0 };
    let next = h_off - amount;
    if next.is_finite() {
        next.max(0.0).min(max)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_len_never_panics_and_fits() {
        for view in [25.0, 0.0, -5.0, f32::NAN, f32::INFINITY, 1000.0] {
            for content in [0.0, -1.0, 10.0, 25.0, 5000.0, f32::NAN, f32::INFINITY] {
                let t = thumb_len(view, content, 28.0);
                assert!(t.is_finite(), "{view} {content}");
                assert!(t >= 0.0);
                if view.is_finite() && view > 0.0 {
                    assert!(t <= view, "{view} {content} -> {t}");
                } else {
                    assert_eq!(t, 0.0);
                }
            }
        }
    }

    #[test]
    fn thumb_len_small_view_is_view_not_min() {
        assert_eq!(thumb_len(25.0, 100.0, 28.0), 25.0);
        assert_eq!(thumb_len(500.0, 100_000.0, 28.0), 28.0);
        assert_eq!(thumb_len(500.0, 1000.0, 28.0), 250.0);
    }

    #[test]
    fn thumb_offset_guards_division() {
        assert_eq!(thumb_offset(10.0, 0.0, 100.0, 30.0), 0.0);
        assert_eq!(thumb_offset(f32::NAN, 50.0, 100.0, 30.0), 0.0);
        assert_eq!(thumb_offset(25.0, 50.0, 100.0, 30.0), 35.0);
        assert_eq!(thumb_offset(25.0, 50.0, 25.0, 25.0), 0.0);
        assert_eq!(thumb_offset(999.0, 50.0, 100.0, 30.0), 70.0);
    }

    #[test]
    fn wheel_decision() {
        assert_eq!(wheel_horizontal(10.0, 2.0, false), Some(10.0));
        assert_eq!(wheel_horizontal(-4.0, 4.0, false), Some(-4.0));
        assert_eq!(wheel_horizontal(0.0, 12.0, false), None);
        assert_eq!(wheel_horizontal(0.2, 0.1, false), None);
        assert_eq!(wheel_horizontal(0.0, 12.0, true), Some(12.0));
        assert_eq!(wheel_horizontal(0.0, 0.2, true), None);
        assert_eq!(wheel_horizontal(f32::NAN, 3.0, true), None);
        // macOS already turns Shift+wheel into a horizontal delta.
        assert_eq!(wheel_horizontal(-9.0, 0.0, true), Some(-9.0));
    }

    #[test]
    fn lists_are_locked_to_their_axis() {
        use gpui::Styled as _;
        let list = gpui::uniform_list("t", 3, |_, _, _| Vec::<gpui::Div>::new());
        let mut list = vertical_only(list);
        assert_eq!(list.style().restrict_scroll_to_axis, Some(true));
    }

    #[test]
    fn h_off_stays_in_range() {
        assert_eq!(scrolled_h_off(0.0, 50.0, 100.0), 0.0);
        assert_eq!(scrolled_h_off(0.0, -50.0, 100.0), 50.0);
        assert_eq!(scrolled_h_off(90.0, -50.0, 100.0), 100.0);
        assert_eq!(scrolled_h_off(10.0, -5.0, f32::NAN), 0.0);
        assert_eq!(scrolled_h_off(10.0, -5.0, -3.0), 0.0);
    }
}
