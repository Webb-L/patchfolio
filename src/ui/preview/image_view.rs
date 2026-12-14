use crate::ui::{context_menu, message};
use gpui_kit::{
    base::Toolbar,
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        label::Label,
        scroll::{ScrollableElement, ScrollbarAxis},
    },
    prelude::*,
    *,
};
use std::{cell::Cell, rc::Rc, sync::Arc};

const GUTTER: f32 = 12.;

#[derive(Default)]
pub(in crate::ui) struct ImageZoom {
    percent: Option<f32>,
    scroll: ScrollHandle,
    last_offset: Point<Pixels>,
    drag: Option<Point<Pixels>>,
}

pub(in crate::ui) trait ImageViewer: 'static {
    fn zoom(&mut self, pane: usize) -> &mut ImageZoom;

    fn adjust(&mut self, action: Zoom, size: (u32, u32), anchor: Option<Point<Pixels>>) {
        self.zoom(0).apply(action, size, anchor);
    }
}

#[derive(Clone, Copy)]
pub(in crate::ui) enum Zoom {
    Factor(f32),
    Actual,
    Detail,
    Fit,
}

const ACTIONS: [(Zoom, &str, &str, Option<assets::IconName>); 4] = [
    (
        Zoom::Factor(0.8),
        "image-out",
        "files_zoom_out",
        Some(assets::IconName::Minus),
    ),
    (
        Zoom::Factor(1.25),
        "image-in",
        "files_zoom_in",
        Some(assets::IconName::Plus),
    ),
    (Zoom::Actual, "image-actual", "files_zoom_actual", None),
    (
        Zoom::Fit,
        "image-fit",
        "files_zoom_fit",
        Some(assets::IconName::Maximize),
    ),
];

// Keep the same image pixel under the pointer, including when a centered image starts overflowing.
fn anchored_offset(view: f32, image: f32, old: f32, new: f32, offset: f32, anchor: f32) -> f32 {
    let extent = |scale: f32| (image * scale + 2. * GUTTER - view).max(0.);
    let from_center = anchor - view / 2.;
    let distance = (from_center - offset - extent(old) / 2.) * new / old;
    (from_center - distance - extent(new) / 2.).clamp(-extent(new), 0.)
}

fn linked_axis(
    previous: [Pixels; 2],
    mut offsets: [Pixels; 2],
    limits: [Pixels; 2],
) -> [Pixels; 2] {
    for i in [0, 1] {
        if offsets[i] != previous[i] && limits[i] > px(0.) {
            let fraction = (offsets[i] / limits[i]).clamp(-1., 0.);
            offsets = limits.map(|limit| limit * fraction);
            break;
        }
    }
    offsets
}

impl ImageZoom {
    // Read both handles before drawing so native scrolling and scrollbar drags also propagate.
    pub(in crate::ui) fn sync_pan(panes: &mut [Self; 2]) {
        let previous = panes.each_ref().map(|pane| pane.last_offset);
        let offsets = panes.each_ref().map(|pane| pane.scroll.offset());
        if offsets == previous {
            return;
        }
        let limits = panes.each_ref().map(|pane| pane.scroll.max_offset());
        let x = linked_axis(
            previous.map(|p| p.x),
            offsets.map(|p| p.x),
            limits.map(|p| p.x),
        );
        let y = linked_axis(
            previous.map(|p| p.y),
            offsets.map(|p| p.y),
            limits.map(|p| p.y),
        );
        for (i, pane) in panes.iter_mut().enumerate() {
            pane.last_offset = point(x[i], y[i]);
            pane.scroll.set_offset(pane.last_offset);
        }
    }

    pub(in crate::ui) fn fitting(&self) -> bool {
        self.percent.is_none()
    }

    pub(in crate::ui) fn percent(&self) -> Option<f32> {
        self.percent
    }

    fn enabled(&self, action: Zoom) -> bool {
        match (action, self.percent) {
            (Zoom::Factor(factor), Some(percent)) if factor < 1. => percent > 1.,
            (Zoom::Factor(_), Some(percent)) => percent < 400.,
            (Zoom::Fit, None) | (Zoom::Actual, Some(100.)) => false,
            _ => true,
        }
    }

    pub(in crate::ui) fn apply(
        &mut self,
        action: Zoom,
        (width, height): (u32, u32),
        anchor: Option<Point<Pixels>>,
    ) {
        self.drag = None;
        let view = self.scroll.bounds().size;
        let anchor = anchor.unwrap_or_else(|| point(view.width / 2., view.height / 2.));
        let old = self.percent.unwrap_or_else(|| {
            let fit = |span: Pixels, pixels: u32| (f32::from(span) - GUTTER * 2.) / pixels as f32;
            100. * fit(view.width, width)
                .min(fit(view.height, height))
                .clamp(0.01, 1.)
        });
        let new = match action {
            Zoom::Factor(factor) => (old * factor).clamp(1., 400.),
            Zoom::Detail if old >= 100. => 200.,
            Zoom::Actual | Zoom::Detail => 100.,
            Zoom::Fit => {
                self.percent = None;
                self.last_offset = Point::default();
                self.scroll.set_offset(Point::default());
                return;
            }
        };
        let offset = self.scroll.offset();
        let adjust = |span: Pixels, pixels: u32, start: Pixels, at: Pixels| {
            px(anchored_offset(
                span.into(),
                pixels as f32,
                old / 100.,
                new / 100.,
                start.into(),
                at.into(),
            ))
        };
        self.last_offset = point(
            adjust(view.width, width, offset.x, anchor.x),
            adjust(view.height, height, offset.y, anchor.y),
        );
        self.scroll.set_offset(self.last_offset);
        self.percent = Some(new);
    }

    fn pan(&self, target: Point<Pixels>) {
        let max = self.scroll.max_offset();
        self.scroll.set_offset(point(
            target.x.clamp(-max.x, px(0.)),
            target.y.clamp(-max.y, px(0.)),
        ));
    }

    pub(in crate::ui) fn controls<T: ImageViewer>(
        &self,
        mut bar: Toolbar,
        show_percent: bool,
        size: (u32, u32),
        focus: &FocusHandle,
        cx: &Context<T>,
    ) -> Toolbar {
        for (action, id, key, icon) in ACTIONS {
            let focus = focus.clone();
            let label = message(key);
            let mut button = Button::new(id)
                .ghost()
                .small()
                .accessibility_label(label.clone())
                .tooltip(label)
                .disabled(!self.enabled(action))
                .on_click(cx.listener(move |view, _, w, cx| {
                    view.adjust(action, size, None);
                    w.focus(&focus, cx);
                    cx.notify();
                }));
            button = match icon {
                Some(icon) => button.icon(icon),
                None => button.label("1:1"),
            };
            bar = bar.child(button);
            if show_percent && matches!(action, Zoom::Factor(f) if f < 1.) {
                bar = bar.child(
                    div().w(px(70.)).text_center().child(
                        Label::new(self.percent.map_or_else(
                            || message("files_zoom_fit"),
                            |p| format!("{p:.0}%").into(),
                        ))
                        .text_sm(),
                    ),
                );
            }
        }
        bar
    }

    pub(in crate::ui) fn viewport<T: ImageViewer>(
        &self,
        image: &Arc<RenderImage>,
        (width, height): (u32, u32),
        pane: usize,
        label: SharedString,
        focus: &FocusHandle,
        cx: &Context<T>,
    ) -> AnyElement {
        let picture = img(image.clone());
        let body = div().flex().items_center().justify_center().p(px(GUTTER));
        let body = if let Some(percent) = self.percent {
            let scaled = |value| px(value as f32 * percent / 100.);
            body.flex_none()
                .w(scaled(width) + px(2. * GUTTER))
                .h(scaled(height) + px(2. * GUTTER))
                .min_w_full()
                .min_h_full()
                .child(picture.flex_none().w(scaled(width)).h(scaled(height)))
        } else {
            body.size_full().child(
                picture
                    .size_full()
                    .max_w(px(width as f32))
                    .max_h(px(height as f32))
                    .object_fit(ObjectFit::Contain),
            )
        };
        // The two comparison panes share scroll offsets but have different window origins.
        let origin = Rc::new(Cell::new(Point::default()));
        let measure = origin.clone();
        let wheel = origin.clone();
        let pinch = origin.clone();
        let click_focus = focus.clone();
        let owner = cx.entity().downgrade();
        let items = ACTIONS.map(|(action, _, key, _)| (action, key, self.enabled(action)));
        let body = body
            .on_scroll(cx.listener(move |view, event: &ScrollEvent, _, cx| {
                let factor = match event.delta {
                    ScrollDelta::Lines(delta) if delta.y != 0. && !event.modifiers.shift => {
                        1.25_f32.powf(delta.y.clamp(-1., 1.))
                    }
                    ScrollDelta::Pixels(delta) if event.modifiers.secondary(cx) => {
                        (f32::from(delta.y) * 0.005).exp()
                    }
                    _ => return,
                };
                view.adjust(
                    Zoom::Factor(factor),
                    (width, height),
                    Some(event.position - wheel.get()),
                );
                cx.stop_propagation();
                cx.notify();
            }))
            .on_pinch(cx.listener(move |view, event: &PinchEvent, _, cx| {
                if event.delta != 0. {
                    view.adjust(
                        Zoom::Factor(1. + event.delta),
                        (width, height),
                        Some(event.position - pinch.get()),
                    );
                    cx.stop_propagation();
                    cx.notify();
                }
            }));
        context_menu::attach(
            div()
                .id("image-viewport")
                .role(Role::Image)
                .aria_label(label)
                .track_focus(focus)
                .flex_1()
                .min_h_0()
                .min_w_0()
                .relative()
                .border_1()
                .border_color(transparent_black())
                .focus_visible(|s| s.border_color(cx.theme().ring))
                .overflow_hidden()
                .when(!self.fitting(), |d| {
                    d.cursor(if self.drag.is_some() {
                        CursorStyle::ClosedHand
                    } else {
                        CursorStyle::OpenHand
                    })
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &MouseDownEvent, w, cx| {
                        w.focus(&click_focus, cx);
                        let zoom = view.zoom(pane);
                        if event.click_count == 2 {
                            let action = if zoom.fitting() {
                                Zoom::Detail
                            } else {
                                Zoom::Fit
                            };
                            view.adjust(
                                action,
                                (width, height),
                                Some(event.position - origin.get()),
                            );
                        } else if !zoom.fitting() {
                            zoom.drag = Some(event.position - zoom.scroll.offset());
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
                    let zoom = view.zoom(pane);
                    if let Some(start) = zoom.drag
                        && event.pressed_button == Some(MouseButton::Left)
                    {
                        zoom.pan(event.position - start);
                        cx.notify();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        if view.zoom(pane).drag.take().is_some() {
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        if view.zoom(pane).drag.take().is_some() {
                            cx.notify();
                        }
                    }),
                )
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                    let zoom = view.zoom(pane);
                    let step = px(48.);
                    let offset = zoom.scroll.offset();
                    match event.keystroke.key.as_str() {
                        "left" if !zoom.fitting() => zoom.pan(offset + point(step, px(0.))),
                        "right" if !zoom.fitting() => zoom.pan(offset - point(step, px(0.))),
                        "up" => zoom.pan(offset + point(px(0.), step)),
                        "down" => zoom.pan(offset - point(px(0.), step)),
                        "=" | "+" => view.adjust(Zoom::Factor(1.25), (width, height), None),
                        "-" => view.adjust(Zoom::Factor(0.8), (width, height), None),
                        "1" => view.adjust(Zoom::Actual, (width, height), None),
                        "0" => view.adjust(Zoom::Fit, (width, height), None),
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    canvas(
                        move |bounds, _, _| measure.set(bounds.origin),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(
                    div()
                        .id("image-scroll")
                        .size_full()
                        .overflow_scroll()
                        .track_scroll(&self.scroll)
                        .child(body),
                )
                .scrollbar(&self.scroll, ScrollbarAxis::Both),
            move |mut menu, _, _| {
                for (action, key, enabled) in items {
                    menu = menu.item(context_menu::target_item(
                        message(key),
                        enabled,
                        owner.clone(),
                        move |view, _, cx| {
                            view.adjust(action, (width, height), None);
                            cx.notify();
                            true
                        },
                    ));
                }
                menu
            },
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{ImageZoom, Zoom, anchored_offset, linked_axis, px};

    #[test]
    fn image_pan_tracks_either_version_by_scroll_fraction() {
        let limits = [px(800.), px(200.)];
        let left = linked_axis([px(0.); 2], [px(-400.), px(0.)], limits);
        assert_eq!(left, [px(-400.), px(-100.)]);
        let right = linked_axis(left, [left[0], px(-150.)], limits);
        assert_eq!(right, [px(-600.), px(-150.)]);
        assert_eq!(linked_axis(right, right, limits), right);
        assert_eq!(
            linked_axis(right, [px(-900.), right[1]], limits),
            [px(-800.), px(-200.)]
        );
        assert_eq!(
            linked_axis([px(0.); 2], [px(0.), px(-80.)], [px(0.), px(200.)]),
            [px(0.), px(-80.)]
        );
    }

    #[test]
    fn image_zoom_limits_reset_and_actual_size() {
        let mut zoom = ImageZoom::default();
        let size = (3840, 2160);
        zoom.apply(Zoom::Actual, size, None);
        assert_eq!(zoom.percent(), Some(100.));
        zoom.apply(Zoom::Factor(8.), size, None);
        assert_eq!(zoom.percent(), Some(400.));
        zoom.apply(Zoom::Factor(0.001), size, None);
        assert_eq!(zoom.percent(), Some(1.));
        zoom.apply(Zoom::Fit, size, None);
        assert!(zoom.fitting());
    }

    #[test]
    fn zoom_keeps_the_anchor_and_clamps_at_the_edges() {
        assert_eq!(anchored_offset(424., 800., 0.5, 1., 0., 112.), -100.);
        assert_eq!(anchored_offset(424., 800., 1., 0.5, -100., 112.), 0.);
        assert_eq!(anchored_offset(424., 800., 1., 2., -125., 212.), -450.);
        assert_eq!(anchored_offset(424., 800., 1., 0.8, 0., 212.), 0.);
    }
}
