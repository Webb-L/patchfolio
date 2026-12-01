use super::*;
use gpui_kit::component::resizable::{HandleEdge, resize_handle};

#[derive(Clone, Copy, Default)]
pub(super) struct PaneSizes {
    changes: Option<Pixels>,
    stacked_changes: Option<Pixels>,
    refs: Option<Pixels>,
    graph: Option<Pixels>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Pane {
    Changes,
    StackedChanges,
    References,
    Graph,
    GraphBottom,
}

impl PaneSizes {
    pub(super) fn from_session(layout: crate::storage::SessionLayout) -> Self {
        let size = |v: f32| v.is_finite().then_some(px(v));
        Self {
            changes: layout.changes.and_then(size),
            stacked_changes: layout.stacked_changes.and_then(size),
            refs: layout.references.and_then(size),
            graph: layout.graph.and_then(size),
        }
    }

    pub(super) fn session_layout(self, graph_at_bottom: bool) -> crate::storage::SessionLayout {
        crate::storage::SessionLayout {
            graph_at_bottom,
            changes: self.changes.map(f32::from),
            stacked_changes: self.stacked_changes.map(f32::from),
            references: self.refs.map(f32::from),
            graph: self.graph.map(f32::from),
        }
    }

    fn value(&mut self, pane: Pane) -> &mut Option<Pixels> {
        match pane {
            Pane::Changes => &mut self.changes,
            Pane::StackedChanges => &mut self.stacked_changes,
            Pane::References => &mut self.refs,
            Pane::Graph | Pane::GraphBottom => &mut self.graph,
        }
    }
}

impl FolderView {
    pub(super) fn split(
        &self,
        pane: Pane,
        first: AnyElement,
        second: AnyElement,
        w: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let size = w.viewport_size();
        let reverse = pane == Pane::GraphBottom;
        let vertical = matches!(pane, Pane::StackedChanges | Pane::Graph | Pane::GraphBottom);
        let available = if vertical {
            size.height - px(76.)
        } else {
            size.width
        };
        let (key, initial, min, rest) = match pane {
            Pane::References => (
                "resize",
                if size.width < px(960.) {
                    px(180.)
                } else {
                    px(250.)
                },
                px(140.),
                px(290.),
            ),
            Pane::Changes => (
                "resize",
                (available * 0.36).min(px(510.)),
                px(180.),
                px(280.),
            ),
            Pane::StackedChanges => ("resize_changes_height", px(215.), px(64.), px(220.)),
            Pane::Graph => ("history_resize", available * 0.53, px(105.), px(145.)),
            Pane::GraphBottom => ("history_resize", available * 0.47, px(145.), px(105.)),
        };
        let max = (available - rest).max(min);
        let mut sizes = self.panes;
        let stored = sizes
            .value(pane)
            .map(|size| if reverse { available - size } else { size });
        let value = stored.unwrap_or(initial).clamp(min, max);
        let axis = if vertical {
            Axis::Vertical
        } else {
            Axis::Horizontal
        };
        let adjust = move |this: &mut Self, n: Pixels, cx: &mut Context<Self>| {
            let value = n.clamp(min, max);
            *this.panes.value(pane) = Some(if reverse { available - value } else { value });
            cx.notify();
        };
        let inc = cx.entity().downgrade();
        let dec = inc.clone();
        let divider = resize_handle(key, axis)
            .inside(HandleEdge::Trailing)
            .on_drag(pane, |_, _, _, cx| cx.new(|_| Empty))
            .focusable()
            .tab_stop(true)
            .role(Role::Splitter)
            .aria_orientation(if vertical {
                Orientation::Horizontal
            } else {
                Orientation::Vertical
            })
            .aria_label(message(key))
            .aria_min_numeric_value(f32::from(min) as f64)
            .aria_max_numeric_value(f32::from(max) as f64)
            .aria_numeric_value(f32::from(value) as f64)
            .focus_visible(|s| s.bg(cx.theme().ring))
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = inc.update(cx, |v, cx| adjust(v, value + px(16.), cx));
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = dec.update(cx, |v, cx| adjust(v, value - px(16.), cx));
            })
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                let delta = match (vertical, e.keystroke.key.as_str()) {
                    (true, "up") | (false, "left") => -16.,
                    (true, "down") | (false, "right") => 16.,
                    _ => return,
                };
                adjust(this, value + px(delta), cx);
                cx.stop_propagation();
            }));
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(vertical, |d| d.flex_col())
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<Pane>, _, cx| {
                if *e.drag(cx) == pane {
                    let offset = e.event.position - e.bounds.origin;
                    adjust(this, if vertical { offset.y } else { offset.x }, cx);
                }
            }))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .min_w_0()
                    .flex_none()
                    .when(vertical, |d| d.h(value).w_full().border_b_1())
                    .when(!vertical, |d| d.w(value).h_full().border_r_1())
                    .border_color(cx.theme().border)
                    .child(first)
                    .child(divider),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(second),
            )
            .into_any_element()
    }
}
