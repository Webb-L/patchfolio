use super::*;
use crate::files::{EncodedImage, MAX_SVG_BYTES};
use crate::ui::preview::image_view::{ImageViewer, ImageZoom};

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

impl ImageViewer for FolderView {
    fn zoom(&mut self, _: usize) -> &mut ImageZoom {
        &mut self.files.image_zoom
    }
}

fn image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            [
                "png", "jpg", "jpeg", "jfif", "gif", "bmp", "ico", "tiff", "tif", "webp", "svg",
            ]
            .iter()
            .any(|name| ext.eq_ignore_ascii_case(name))
        })
}

impl FilesPage {
    // Resolve neighbors on navigation and directory updates, never on each drag frame.
    pub(super) fn refresh_image_neighbors(&mut self, pending: Option<&Path>) {
        self.image_neighbors = [None, None];
        let Some(doc) = self.document.as_ref().filter(|doc| {
            doc.generation == self.generation
                && (doc.has_svg_preview() || matches!(&*doc.content, DocumentContent::Image(..)))
        }) else {
            return;
        };
        let current = pending.unwrap_or(&doc.path);
        let Some(siblings) = current.parent().and_then(|parent| self.dirs.get(parent)) else {
            return;
        };
        let Some(pos) = siblings.iter().position(|row| row.entry.path == current) else {
            return;
        };
        let eligible = |row: &&ListedEntry| {
            row.entry.kind == EntryKind::File
                && image_path(&row.entry.path)
                && (!self.changed_only || git_status(&self.git_changes, &row.entry.path).is_some())
        };
        self.image_neighbors = [
            siblings[..pos].iter().rev().find(eligible),
            siblings[pos + 1..].iter().find(eligible),
        ]
        .map(|row| row.map(|r| r.entry.path.clone()));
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
                Some(source) => Ok(EncodedImage::svg(source.to_string().into_bytes())),
                // The source editor may show only an excerpt of a long Base64 attribute.
                None => scope
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
                    .and_then(|scope| scope.change_image(&path, true))
                    .and_then(|image| image.ok_or_else(|| io::ErrorKind::InvalidData.into())),
            }
            .and_then(|image| cached_image(image, 2048));
            match image {
                Ok(preview) => SvgView::Image(preview.image, preview.size),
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
            SvgView::Image(image, size) => (toolbar, self.image_viewport(image, *size, cx)),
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

    fn step_image(&mut self, next: bool, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.files.image_neighbors[usize::from(next)].clone() {
            self.navigate_file(path, None, w, cx);
        }
    }

    pub(super) fn image_viewport(
        &self,
        image: &Arc<RenderImage>,
        size: (u32, u32),
        cx: &Context<Self>,
    ) -> AnyElement {
        let zoom = &self.files.image_zoom;
        let focus = self.files.preview_focus();
        let mut bar = Toolbar::new("image-navigation")
            .aria_label(message("files_image_preview"))
            .flex()
            .items_center()
            .flex_wrap()
            .gap_1()
            .flex_none()
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                file_icon_button("image-tree", "image_back", assets::IconName::PanelLeft)
                    .on_click(cx.listener(|this, _, w, cx| this.return_to_tree(w, cx))),
            );
        for (next, key, icon) in [
            (false, "image_previous", assets::IconName::ArrowLeft),
            (true, "image_next", assets::IconName::ArrowRight),
        ] {
            bar = bar.child(
                file_icon_button(key, key, icon)
                    .disabled(self.files.image_neighbors[usize::from(next)].is_none())
                    .on_click(cx.listener(move |this, _, w, cx| this.step_image(next, w, cx))),
            );
        }
        bar = bar
            .child(
                Label::new(format!("{} × {} px", size.0, size.1))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_center()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(message("image_gestures")),
            );
        bar = zoom.controls(bar, true, size, focus, cx);
        let expanded = self.files.image_expanded;
        bar = bar.child(
            Button::new("image-expand")
                .small()
                .ghost()
                .label(message(if expanded {
                    "image_restore"
                } else {
                    "image_expand"
                }))
                .on_click(cx.listener(|this, _, w, cx| this.expand_image(w, cx))),
        );
        v_flex()
            .id("files-image-preview")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
                if event.keystroke.modifiers.number_of_modifiers() != 0 {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" if this.files.image_expanded => this.expand_image(w, cx),
                    "escape" | "f6" => this.return_to_tree(w, cx),
                    "f" => this.expand_image(w, cx),
                    "pageup" => this.step_image(false, w, cx),
                    "pagedown" => this.step_image(true, w, cx),
                    "left" | "right"
                        if this.files.image_zoom.fitting()
                            && this.files.preview_focus().is_focused(w) =>
                    {
                        this.step_image(event.keystroke.key == "right", w, cx)
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(zoom.viewport(image, size, 0, message("files_image_preview"), focus, cx))
            .child(bar)
            .into_any_element()
    }

    fn return_to_tree(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        cancel(&mut self.files.read);
        self.files.refresh_image_neighbors(None);
        self.focus_file_tree(w, cx);
    }

    fn expand_image(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.files.image_expanded = !self.files.image_expanded;
        self.focus_file_document(w, cx);
        cx.notify();
    }
}
