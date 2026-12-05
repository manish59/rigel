//! Where interactive elements were laid out, so the QA driver can click them like a user.
//!
//! [`idiv`] is `div().id(id)` plus, in `--qa` runs only, an invisible probe child that
//! records the element's bounds, the part of it not clipped by a scrolling or overflow
//! parent, and whether it is the element the mouse would hit (not covered by an overlay).
//! In normal runs it is exactly `div().id(id)`.

use std::cell::RefCell;
use std::collections::HashMap;

use gpui::prelude::*;
use gpui::{Bounds, Div, ElementId, HitboxBehavior, Pixels, Stateful, canvas, div};

/// One recorded element.
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    /// Laid-out bounds (window coordinates).
    pub bounds: Bounds<Pixels>,
    /// The part not clipped by a parent's content mask.
    pub visible: Bounds<Pixels>,
    /// The clip of the nearest scrolling or overflow parent (window coordinates).
    pub clip: Bounds<Pixels>,
    /// The mouse, where it is now, would reach this element.
    pub hovered: bool,
}

thread_local! {
    static MARKS: RefCell<HashMap<String, Mark>> = RefCell::new(HashMap::new());
}

/// `div().id(id)`, findable by the QA driver under `id`'s text (`"send"`, `"recent-0"`).
pub fn idiv(id: impl Into<ElementId>) -> Stateful<Div> {
    let id = id.into();
    // Tests find the same elements by their debug selector (`cx.debug_bounds("send")`).
    #[cfg(test)]
    let d = {
        let key = id.to_string();
        div().debug_selector(move || key.clone())
    };
    #[cfg(not(test))]
    let d = div();
    if !super::active() {
        return d.id(id);
    }
    let key = id.to_string();
    d.id(id).child(probe(key))
}

/// The probe as an element (installed into gpui-component's inputs, keyed `input-<id>`).
pub fn probe_any(key: String) -> gpui::AnyElement {
    probe(key).into_any_element()
}

fn probe(key: String) -> impl IntoElement {
    canvas(
        |bounds, window, _| {
            let mask = window.content_mask().bounds;
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
            (bounds, mask, hitbox)
        },
        move |_, (bounds, mask, hitbox), window, _| {
            let mark = Mark {
                bounds,
                visible: bounds.intersect(&mask),
                clip: mask,
                hovered: hitbox.is_hovered(window),
            };
            MARKS.with(|m| m.borrow_mut().insert(key.clone(), mark));
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Forget every mark (the next frame records the elements it draws).
pub fn clear() {
    MARKS.with(|m| m.borrow_mut().clear());
}

/// The mark of `key` from the frames drawn since the last [`clear`].
pub fn get(key: &str) -> Option<Mark> {
    MARKS.with(|m| m.borrow().get(key).copied())
}

/// Every recorded key starting with `prefix` (sorted).
pub fn keys(prefix: &str) -> Vec<String> {
    let mut v: Vec<String> = MARKS.with(|m| {
        m.borrow()
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect()
    });
    v.sort();
    v
}
