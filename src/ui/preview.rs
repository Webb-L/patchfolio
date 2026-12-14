pub(super) mod image_view;
use crate::{files::EncodedImage, storage::AppSettings};
use gpui_kit::{base::ScrollbarHandle, component::input::EditorState, *};
use std::{
    cell::Cell,
    collections::VecDeque,
    io,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex, OnceLock},
};

pub(super) const IMAGE_EDGE: u32 = 4096;

#[derive(Clone)]
pub(super) struct ImagePreview {
    pub image: Arc<RenderImage>,
    pub size: (u32, u32),
}

struct CachedImage {
    digest: [u8; 32],
    edge: u32,
    result: Arc<OnceLock<Result<ImagePreview, io::ErrorKind>>>,
}

pub(super) fn cached_image(source: EncodedImage, edge: u32) -> io::Result<ImagePreview> {
    static CACHE: Mutex<VecDeque<CachedImage>> = Mutex::new(VecDeque::new());
    let digest = source.digest();
    let slot = {
        let mut cache = CACHE.lock().unwrap();
        let entry = cache
            .iter()
            .position(|entry| entry.digest == digest && entry.edge == edge)
            .and_then(|index| cache.remove(index))
            .unwrap_or_else(|| CachedImage {
                digest,
                edge,
                result: Arc::default(),
            });
        let slot = entry.result.clone();
        cache.push_front(entry);
        slot
    };
    // Only requests for the same content and size wait for one another.
    if let Some(result) = slot.get() {
        return result.clone().map_err(Into::into);
    }
    let result = slot.get_or_init(|| {
        let rgba = source.decode().map_err(|error| error.kind())?;
        Ok(ImagePreview {
            size: rgba.dimensions(),
            image: raster_render_image(rgba, edge),
        })
    });
    // Three 3840 × 2160 BGRA previews fit without evicting one another.
    trim_images(&mut CACHE.lock().unwrap(), 96 * 1024 * 1024);
    result.clone().map_err(Into::into)
}

fn trim_images(cache: &mut VecDeque<CachedImage>, mut remaining: usize) {
    let mut count = 0;
    cache.retain(|entry| match entry.result.get() {
        None => true,
        Some(Err(_)) => false,
        Some(Ok(preview)) => {
            count += 1;
            let bytes = preview.image.as_bytes(0).unwrap().len();
            if count > 128 || bytes > remaining {
                return false;
            }
            remaining -= bytes;
            true
        }
    });
}

pub(super) fn raster_render_image(mut rgba: ::image::RgbaImage, max_edge: u32) -> Arc<RenderImage> {
    if rgba.width() > max_edge || rgba.height() > max_edge {
        rgba = ::image::DynamicImage::ImageRgba8(rgba)
            .thumbnail(max_edge, max_edge)
            .into_rgba8();
    }
    // GPUI's sprite atlas takes BGRA.
    for [red, _, blue, _] in rgba.as_chunks_mut::<4>().0 {
        std::mem::swap(red, blue);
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

#[cfg(test)]
mod tests {
    use super::{Arc, CachedImage, EncodedImage, VecDeque, cached_image, trim_images};

    #[test]
    fn concurrent_image_previews_share_only_matching_sizes() {
        let load = |edge| {
            let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"/>"#;
            cached_image(EncodedImage::svg(svg.to_vec()), edge).unwrap()
        };
        let full = std::thread::scope(|scope| {
            let other = scope.spawn(|| load(16));
            let preview = load(16);
            assert!(Arc::ptr_eq(&preview.image, &other.join().unwrap().image));
            preview
        });
        let small = load(8);
        assert_eq!(small.size, (16, 8));
        assert_eq!(small.image.size(0).width.0, 8);
        assert!(!Arc::ptr_eq(&full.image, &small.image));

        let mut cache = VecDeque::from([small, full].map(|preview| CachedImage {
            digest: [0; 32],
            edge: preview.image.size(0).width.0 as u32,
            result: Arc::new(Ok(preview).into()),
        }));
        trim_images(&mut cache, 16 * 8 * 4);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[0].edge, 8);
    }
}
