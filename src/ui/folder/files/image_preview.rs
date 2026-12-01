use super::*;
use gpui_kit::component::scroll::ScrollbarAxis;

#[derive(Default)]
pub(super) struct ImageZoom {
    percent: Option<f32>,
    scroll: ScrollHandle,
}

#[derive(Clone, Copy)]
enum ZoomAction {
    Out,
    In,
    Fit,
}

impl ZoomAction {
    const ALL: [(Self, &'static str, &'static str, assets::IconName); 3] = [
        (
            Self::Out,
            "files-zoom-out",
            "files_zoom_out",
            assets::IconName::Minus,
        ),
        (
            Self::In,
            "files-zoom-in",
            "files_zoom_in",
            assets::IconName::Plus,
        ),
        (
            Self::Fit,
            "files-zoom-fit",
            "files_zoom_fit",
            assets::IconName::Maximize,
        ),
    ];

    fn apply(self, zoom: &mut ImageZoom, (width, height): (u32, u32)) {
        let fit = || {
            let bounds = zoom.scroll.bounds().size;
            let width_ratio = f32::from(bounds.width - px(32.)) / width as f32;
            let height_ratio = f32::from(bounds.height - px(32.)) / height as f32;
            (100. * width_ratio.min(height_ratio)).clamp(1., 100.)
        };
        let scale = zoom.percent.unwrap_or_else(fit);
        zoom.percent = match self {
            Self::Out => Some((scale / 1.25).max(1.)),
            Self::In => Some((scale * 1.25).min(400.)),
            Self::Fit => None,
        };
        if zoom.percent.is_none() {
            zoom.scroll.set_offset(point(px(0.), px(0.)));
        }
    }

    fn enabled(self, zoom: &ImageZoom) -> bool {
        match (self, zoom.percent) {
            (Self::Out, Some(scale)) => scale > 1.,
            (Self::In, Some(scale)) => scale < 400.,
            (Self::Fit, None) => false,
            _ => true,
        }
    }
}

impl FolderView {
    pub(super) fn image_zoom_toolbar(
        &self,
        mut toolbar: Toolbar,
        (width, height): (u32, u32),
        cx: &Context<Self>,
    ) -> Toolbar {
        let zoom = &self.files.image_zoom;
        toolbar = toolbar.child(
            Label::new(format!("{width} × {height} px")).text_color(cx.theme().muted_foreground),
        );
        for (action, id, key, icon) in ZoomAction::ALL {
            toolbar = toolbar.child(
                file_icon_button(id, key, icon)
                    .small()
                    .disabled(!action.enabled(zoom))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        action.apply(&mut this.files.image_zoom, (width, height));
                        cx.notify();
                    })),
            );
        }
        toolbar.child(Label::new(zoom.percent.map_or_else(
            || message("files_zoom_fit"),
            |percent| format!("{percent:.0}%").into(),
        )))
    }

    pub(super) fn image_viewport(
        &self,
        image: &Arc<RenderImage>,
        (width, height): (u32, u32),
        cx: &Context<Self>,
    ) -> AnyElement {
        let zoom = &self.files.image_zoom;
        let image = img(image.clone());
        let body = if let Some(percent) = zoom.percent {
            let width = px(width as f32 * percent / 100.);
            let height = px(height as f32 * percent / 100.);
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .p_4()
                .w(width + px(32.))
                .h(height + px(32.))
                .min_w_full()
                .min_h_full()
                .child(image.flex_none().w(width).h(height))
        } else {
            div()
                .flex()
                .items_center()
                .justify_center()
                .size_full()
                .p_4()
                .child(
                    image
                        .size_full()
                        .max_w(px(width as f32))
                        .max_h(px(height as f32))
                        .object_fit(ObjectFit::Contain),
                )
        };
        let owner = cx.entity().downgrade();
        let ring = cx.theme().ring;
        context_menu::attach(
            div()
                .id("files-image-preview")
                .role(Role::Image)
                .aria_label(message("files_image_preview"))
                .track_focus(self.files.preview_focus())
                .flex_1()
                .min_h_0()
                .min_w_0()
                .relative()
                .border_1()
                .border_color(gpui_kit::transparent_black())
                .focus_visible(move |style| style.border_color(ring))
                .overflow_hidden()
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    let zoom = &mut this.files.image_zoom;
                    let key = event.keystroke.key.as_str();
                    let step = px(48.);
                    let delta = match key {
                        "left" => point(step, px(0.)),
                        "right" => point(-step, px(0.)),
                        "up" => point(px(0.), step),
                        "down" => point(px(0.), -step),
                        "=" | "+" | "-" | "0" => {
                            let action = match key {
                                "-" => ZoomAction::Out,
                                "0" => ZoomAction::Fit,
                                _ => ZoomAction::In,
                            };
                            action.apply(zoom, (width, height));
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        _ => return,
                    };
                    let offset = zoom.scroll.offset() + delta;
                    let max = zoom.scroll.max_offset();
                    zoom.scroll.set_offset(point(
                        offset.x.clamp(-max.x, px(0.)),
                        offset.y.clamp(-max.y, px(0.)),
                    ));
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    div()
                        .id("files-image-scroll")
                        .size_full()
                        .overflow_scroll()
                        .track_scroll(&zoom.scroll)
                        .child(body),
                )
                .scrollbar(&zoom.scroll, ScrollbarAxis::Both),
            move |mut menu, _, cx| {
                for (action, _, key, _) in ZoomAction::ALL {
                    let enabled = owner
                        .upgrade()
                        .is_some_and(|view| action.enabled(&view.read(cx).files.image_zoom));
                    menu = menu.item(context_menu::target_item(
                        message(key),
                        enabled,
                        owner.clone(),
                        move |this, _, cx| {
                            let Some(DocumentContent::Image(_, size)) =
                                this.files.document.as_ref().map(|doc| doc.content.as_ref())
                            else {
                                return false;
                            };
                            action.apply(&mut this.files.image_zoom, *size);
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
