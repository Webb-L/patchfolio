use crate::storage::AppSettings;
use gpui_kit::{base::ScrollbarHandle, component::input::EditorState, *};
use std::{cell::Cell, path::Path, rc::Rc, sync::Arc};

pub(super) fn raster_render_image(mut rgba: ::image::RgbaImage, max_edge: u32) -> Arc<RenderImage> {
    if rgba.width() > max_edge || rgba.height() > max_edge {
        rgba = ::image::DynamicImage::ImageRgba8(rgba)
            .thumbnail(max_edge, max_edge)
            .into_rgba8();
    }
    // GPUI's sprite atlas takes BGRA.
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([::image::Frame::new(rgba)]))
}

struct Wrapping(bool);

impl Global for Wrapping {}

pub(super) fn set_wrapping(wrap: bool, cx: &mut App) {
    if cx
        .try_global::<Wrapping>()
        .is_none_or(|current| current.0 != wrap)
    {
        cx.set_global(Wrapping(wrap));
    }
}

pub(super) fn wrapping(cx: &App) -> bool {
    cx.try_global::<Wrapping>()
        .map(|wrap| wrap.0)
        .unwrap_or_else(|| AppSettings::default().preview_wrap)
}

pub(super) fn observe_wrapping<T: 'static>(cx: &mut Context<T>, update: impl Fn(&mut T) + 'static) {
    cx.observe_global::<Wrapping>(move |this, cx| {
        update(this);
        cx.notify();
    })
    .detach();
}

pub(super) fn editor(window: &mut Window, cx: &mut Context<EditorState>) -> EditorState {
    cx.observe_global::<Wrapping>(|editor, cx| editor.update_soft_wrap(wrapping(cx), cx))
        .detach();
    EditorState::new(window, cx).soft_wrap(wrapping(cx))
}

pub(super) fn set_editor_language(
    editor: &mut EditorState,
    path: Option<&Path>,
    cx: &mut Context<EditorState>,
) {
    let language = path
        .and_then(super::diff::syntax::language_token)
        .unwrap_or("text");
    if editor.language_name().as_str() != language {
        editor.set_highlighter(language.to_owned(), cx);
    }
}

pub(super) fn rows() -> ListState {
    ListState::new(0, ListAlignment::Top, px(104.))
}

pub(super) fn menu_anchor(rows: &ListState, index: usize) -> Option<Point<Pixels>> {
    let viewport = rows.viewport_bounds();
    rows.bounds_for_item(index)
        .map(|bounds| point(viewport.left(), bounds.bottom().min(viewport.bottom())))
}

#[derive(Clone)]
pub(super) struct HorizontalPan {
    rows: ListState,
    offset: Rc<Cell<Pixels>>,
    width: Pixels,
    gutter: Pixels,
    columns: f32,
}

impl HorizontalPan {
    pub(super) fn new(
        rows: &ListState,
        offset: &Rc<Cell<Pixels>>,
        width: Pixels,
        gutter: Pixels,
        paired: bool,
    ) -> Self {
        Self {
            rows: rows.clone(),
            offset: offset.clone(),
            width,
            gutter,
            columns: if paired { 2. } else { 1. },
        }
    }

    fn limit(&self) -> Pixels {
        let code_width =
            (self.viewport_bounds().size.width / self.columns - self.gutter).max(px(0.));
        (self.width - code_width).max(px(0.))
    }

    pub(super) fn position(&self) -> Pixels {
        self.offset.get()
    }

    pub(super) fn move_by(&self, delta: Pixels, window: &mut Window) {
        self.set_offset(point(-(self.position() + delta), px(0.)));
        window.refresh();
    }

    pub(super) fn key(&self, event: &KeyDownEvent, window: &mut Window, cx: &mut App) {
        let delta = match event.keystroke.key.as_str() {
            "left" => -px(64.),
            "right" => px(64.),
            _ => return,
        };
        self.move_by(delta, window);
        cx.stop_propagation();
    }

    pub(super) fn wheel(&self, event: &ScrollEvent, window: &mut Window, cx: &mut App) {
        let delta = event.delta.pixel_delta(px(24.));
        let x = if event.modifiers.shift && delta.x == px(0.) {
            delta.y
        } else if delta.x.abs() >= delta.y.abs() {
            delta.x
        } else {
            px(0.)
        };
        if x != px(0.) {
            self.move_by(-x, window);
            cx.stop_propagation();
        }
    }
}

impl ScrollbarHandle for HorizontalPan {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.rows.viewport_bounds()
    }

    fn offset(&self) -> Point<Pixels> {
        point(-self.position().min(self.limit()), px(0.))
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.offset.set((-offset.x).clamp(px(0.), self.limit()));
    }

    fn content_size(&self) -> Size<Pixels> {
        let viewport = self.viewport_bounds().size;
        size(viewport.width + self.limit(), viewport.height)
    }
}
