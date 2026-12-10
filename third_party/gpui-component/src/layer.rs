//! A nesting-safe replacement for `gpui::deferred` (Rigel patch 5, see RIGEL-PATCHES.md).
//!
//! gpui panics with "cannot call defer_draw during deferred drawing" when a deferred element
//! is prepainted while deferred draws are being prepainted: a dropdown, context menu or popover
//! opened inside another deferred overlay (a dialog, sheet or tool window). [`deferred`] works
//! like gpui's at the top level. Inside a deferred layer it cannot defer again, so it queues its
//! child on the enclosing layer, which lays it out and paints it after its own content: the
//! nested popup is drawn on top of the layer (and takes the mouse) the way gpui would draw it.

use std::cell::RefCell;

use gpui::{
    AnyElement, App, Bounds, Element, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    Pixels, Point, Window,
};

/// A nested layer waiting for its enclosing layer to finish.
struct Pending {
    child: AnyElement,
    offset: Point<Pixels>,
    priority: usize,
}

thread_local! {
    /// One queue per deferred layer being prepainted, innermost last.
    static QUEUES: RefCell<Vec<Vec<Pending>>> = const { RefCell::new(Vec::new()) };
}

/// Draws `child` on top of the page; safe to nest inside another deferred layer.
pub fn deferred(child: impl IntoElement) -> Layer {
    Layer {
        child: Some(
            Guard {
                child: child.into_any_element(),
                overlays: Vec::new(),
            }
            .into_any_element(),
        ),
        priority: 0,
    }
}

/// A deferred layer that queues itself on its enclosing layer when nested.
pub struct Layer {
    child: Option<AnyElement>,
    priority: usize,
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
        _cx: &mut App,
    ) {
        let Some(child) = self.child.take() else {
            return;
        };
        let offset = window.element_offset();
        let pending = Pending {
            child,
            offset,
            priority: self.priority,
        };
        let queued = QUEUES.with(|q| match q.borrow_mut().last_mut() {
            Some(queue) => {
                queue.push(pending);
                None
            }
            None => Some(pending),
        });
        if let Some(p) = queued {
            window.defer_draw(p.child, p.offset, p.priority);
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

impl IntoElement for Layer {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// A deferred layer's content: collects the layers nested in it and draws them last.
struct Guard {
    child: AnyElement,
    overlays: Vec<AnyElement>,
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
        QUEUES.with(|q| q.borrow_mut().push(Vec::new()));
        self.child.prepaint(window, cx);
        let mut nested = QUEUES.with(|q| q.borrow_mut().pop()).unwrap_or_default();
        nested.sort_by_key(|p| p.priority);
        self.overlays.clear();
        for mut p in nested {
            window.with_absolute_element_offset(p.offset, |window| {
                p.child.prepaint(window, cx);
            });
            self.overlays.push(p.child);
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
        self.child.paint(window, cx);
        for overlay in &mut self.overlays {
            overlay.paint(window, cx);
        }
    }
}

impl IntoElement for Guard {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}
