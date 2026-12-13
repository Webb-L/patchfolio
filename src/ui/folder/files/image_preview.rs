use super::*;
use crate::files::{MAX_SVG_BYTES, svg_image};
use gpui_kit::component::scroll::ScrollbarAxis;

#[derive(Default)]
pub(super) enum SvgView {
    #[default]
    Source,
    Loading(Arc<AtomicBool>),
    Image(Arc<RenderImage>, (u32, u32)),
    Failed(&'static str),
}

impl FilesPage {
    pub(super) fn set_svg_view(&mut self, view: SvgView, cx: &mut App) {
        match std::mem::replace(&mut self.svg_view, view) {
            SvgView::Loading(request) => request.store(true, Ordering::Release),
            SvgView::Image(image, _) => cx.defer(move |cx| cx.drop_image(image, None)),
            _ => {}
        }
    }
}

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
    pub(super) fn show_svg_preview(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.files.document.as_ref() else {
            return;
        };
        let source = doc
            .original()
            .map(|_| self.files.editor().read(cx).text().clone());
        let scope = self.files.scope.clone();
        let path = doc.path.clone();
        let request = Arc::new(AtomicBool::new(false));
        self.files
            .set_svg_view(SvgView::Loading(request.clone()), cx);
        self.files.image_zoom = ImageZoom::default();
        let pending = request.clone();
        let task = cx.background_executor().spawn(async move {
            if pending.load(Ordering::Acquire) {
                return SvgView::Source;
            }
            let image = match source {
                Some(source) if source.len() as u64 > MAX_SVG_BYTES => {
                    Err(io::ErrorKind::FileTooLarge.into())
                }
                Some(source) => svg_image(source.to_string().as_bytes()),
                // The source editor may show only an excerpt of a long Base64 attribute.
                None => scope
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
                    .and_then(|scope| scope.change_image(&path, true))
                    .and_then(|image| image.ok_or_else(|| io::ErrorKind::InvalidData.into())),
            };
            match image {
                Ok(image) => {
                    let size = image.dimensions();
                    SvgView::Image(raster_render_image(image, 2048), size)
                }
                Err(err) if err.kind() == io::ErrorKind::FileTooLarge => {
                    SvgView::Failed("files_image_large")
                }
                Err(_) => SvgView::Failed("files_image_invalid"),
            }
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                if !request.load(Ordering::Acquire) {
                    this.files.set_svg_view(result, cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn svg_viewport(
        &self,
        toolbar: Toolbar,
        cx: &Context<Self>,
    ) -> (Toolbar, AnyElement) {
        match &self.files.svg_view {
            SvgView::Image(image, size) => (
                self.image_zoom_toolbar(toolbar, *size, cx),
                self.image_viewport(image, *size, cx),
            ),
            SvgView::Source => unreachable!("SVG viewport requested in source mode"),
            view => (
                toolbar,
                div()
                    .id("files-svg-message")
                    .role(Role::Status)
                    .track_focus(self.files.preview_focus())
                    .border_1()
                    .border_color(transparent_black())
                    .focus_visible(|style| style.border_color(cx.theme().ring))
                    .p_4()
                    .child(Label::new(message(match view {
                        SvgView::Failed(key) => key,
                        _ => "files_busy",
                    })))
                    .into_any_element(),
            ),
        }
    }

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
