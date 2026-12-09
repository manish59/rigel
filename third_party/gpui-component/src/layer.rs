//! A nesting-safe replacement for `gpui::deferred` (Rigel patch 5, see RIGEL-PATCHES.md).
//!
//! gpui panics with "cannot call defer_draw during deferred drawing" when a deferred element
//! is prepainted while deferred draws are being prepainted: a dropdown, context menu or popover
//! opened inside another deferred overlay (a dialog, sheet or tool window). [`deferred`] works
//! like gpui's at the top level and draws its child in place when it is already inside a
//! deferred layer, where it is on top of the page anyway.

use std::cell::Cell;

use gpui::{
    AnyElement, App, Bounds, Element, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    Pixels, Window,
};

thread_local! {
    /// How many deferred layers are being prepainted or painted right now.
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Runs `f` with the layer depth raised by one.
fn nested<R>(f: impl FnOnce() -> R) -> R {
    DEPTH.with(|d| d.set(d.get() + 1));
    let out = f();
    DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    out
}

/// Draws `child` on top of the page; safe to nest inside another deferred layer.
pub fn deferred(child: impl IntoElement) -> Layer {
    Layer {
        child: Some(Guard { child: child.into_any_element() }.into_any_element()),
        priority: 0,
        inline: false,
    }
}

/// A deferred layer that draws in place when nested (see the module docs).
pub struct Layer {
    child: Option<AnyElement>,
    priority: usize,
    inline: bool,
}

impl Layer {
    /// Sets the draw priority (higher draws on top), like `gpui::Deferred::with_priority`.
    pub fn with_priority(mut self, priority: usize) -> Self {
        self.priority = priority;
        self
    }

    /// Same as [`Layer::with_priority`].
    pub fn priority(self, priority: usize) -> Self {
        self.with_priority(priority)
    }
}

impl Element for Layer {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let child = self.child.as_mut().expect("layer child is set until prepaint");
        (child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if DEPTH.with(Cell::get) > 0 {
            self.inline = true;
            if let Some(child) = self.child.as_mut() {
                child.prepaint(window, cx);
            }
        } else if let Some(child) = self.child.take() {
            let offset = window.element_offset();
            window.defer_draw(child, offset, self.priority);
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.inline
            && let Some(child) = self.child.as_mut()
        {
            child.paint(window, cx);
        }
    }
}

impl IntoElement for Layer {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Marks its child's prepaint and paint as "inside a deferred layer".
struct Guard {
    child: AnyElement,
}

impl Element for Guard {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        nested(|| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        nested(|| self.child.paint(window, cx));
    }
}

impl IntoElement for Guard {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}
