use super::*;
use crate::{
    document_command::{self, Kind},
    files::FileIdentity,
};
use gpui_kit::{
    base::text::{
        InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
        MarkdownPlugin, TextView, TextViewStyle,
        editor_host::{BlockNode, Paragraph, parse_markdown},
        markdown_ast as ast,
    },
    component::{
        clipboard::Clipboard,
        menu::{DropdownMenu, PopupMenuItem},
        scroll::{ScrollableElement, ScrollbarAxis},
    },
};
use std::ops::Range;

#[path = "markdown_editing.rs"]
mod editing;

const RUN_BLOCK: &str = "patchfolio-run-block";
const RUN_INLINE: &str = "patchfolio-run-inline";
const MAX_MARKDOWN_IMAGES: usize = 128;
const MAX_MARKDOWN_IMAGE_BYTES: usize = 32 * 1024 * 1024;
const MARKDOWN_IMAGE_EDGE: u32 = 1024;

type PreviewImages = BTreeMap<PathBuf, Option<Arc<RenderImage>>>;

#[derive(Clone, PartialEq, Eq)]
struct RunBlock {
    kind: Kind,
    command: String,
    language: Option<SharedString>,
}

#[derive(Clone)]
struct PreviewCommand {
    owner: WeakEntity<FolderView>,
    generation: u64,
    revision: u64,
}

impl PreviewCommand {
    fn button(&self, start: usize, node: &MarkdownNode) -> Button {
        let action = self.clone();
        let node = node.clone();
        file_icon_button(
            "files-md-view-command",
            "files_command_view",
            assets::IconName::Play,
        )
        .on_click(move |_, w, cx| {
            cx.stop_propagation();
            if let Some(run) = node.data::<RunBlock>() {
                let _ = action.owner.update(cx, |this, cx| {
                    this.view_command(
                        action.generation,
                        action.revision,
                        start,
                        run.clone(),
                        w,
                        cx,
                    )
                });
            }
        })
    }
}

struct InlineCommandPlugin(Option<PreviewCommand>);

impl MarkdownPlugin for InlineCommandPlugin {
    fn name(&self) -> &str {
        RUN_INLINE
    }

    fn parse(&self, node: &ast::Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        parse_inline_command(node, cx)
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        _: &InlineRenderContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let start = node.source_range()?.start;
        Some(InlineElement::new(
            h_flex()
                .id(("files-md-inline-command", start))
                .max_w(px(320.))
                .gap_1()
                .when_some(self.0.as_ref(), |row, action| {
                    row.child(action.button(start, node).xsmall().flex_none())
                })
                .child(
                    div()
                        .min_w_0()
                        .px_1()
                        .rounded_sm()
                        .bg(cx.theme().accent)
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(node.as_text().to_owned()),
                ),
        ))
    }
}

struct Heading {
    label: String,
    slug: String,
    offset: usize,
}

#[derive(Default)]
struct Metadata {
    headings: Vec<Heading>,
    broken: Vec<String>,
    image_paths: Vec<PathBuf>,
    commands: BTreeMap<usize, RunBlock>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    Edit,
    #[default]
    Preview,
    Split,
}

impl Mode {
    fn for_open(at_source_position: bool) -> Self {
        if at_source_position {
            Self::Edit
        } else {
            Self::default()
        }
    }

    fn visible(self, w: &Window) -> Self {
        if self == Self::Split && w.viewport_size().width < px(1060.) {
            Self::Preview
        } else {
            self
        }
    }
}

#[derive(Default)]
pub(super) struct MarkdownPage {
    revision: u64,
    mode: Mode,
    source: Option<(u64, SharedString)>,
    metadata_request: Option<Arc<AtomicBool>>,
    metadata: Option<Metadata>,
    image_request: Option<Arc<AtomicBool>>,
    images: Arc<PreviewImages>,
    running: Arc<AtomicBool>,
    valid: Option<Arc<AtomicBool>>,
}

impl MarkdownPage {
    pub(super) fn edited(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        cancel(&mut self.metadata_request);
        cancel(&mut self.image_request);
        self.metadata = None;
    }
    pub(super) fn reset(&mut self, at_source_position: bool, cx: &mut App) {
        self.invalidate(cx);
        self.mode = Mode::for_open(at_source_position);
    }
    pub(super) fn preview_only(&self, w: &Window) -> bool {
        self.mode.visible(w) == Mode::Preview
    }
    pub(super) fn show_editor(&mut self, w: &Window) {
        if self.preview_only(w) {
            self.mode = Mode::Edit;
        }
    }
    pub(super) fn invalidate(&mut self, cx: &mut App) {
        self.edited();
        self.source = None;
        self.refresh_images(cx);
        self.invalidate_command();
    }
    pub(super) fn refresh_images(&mut self, cx: &mut App) {
        cancel(&mut self.image_request);
        self.replace_images(BTreeMap::new(), cx);
    }
    fn replace_images(&mut self, new: PreviewImages, cx: &mut App) {
        let obsolete = self
            .images
            .iter()
            .filter_map(|(path, image)| {
                let image = image.as_ref()?;
                let still_used = new
                    .get(path)
                    .and_then(Option::as_ref)
                    .is_some_and(|new| Arc::ptr_eq(new, image));
                (!still_used).then(|| image.clone())
            })
            .collect::<Vec<_>>();
        self.images = Arc::new(new);
        if !obsolete.is_empty() {
            cx.defer(move |cx| {
                for image in obsolete {
                    cx.drop_image(image, None);
                }
            });
        }
    }
    fn invalidate_command(&mut self) {
        if let Some(valid) = self.valid.take() {
            valid.store(false, Ordering::Release);
        }
    }
    pub(super) fn running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
}
impl Drop for MarkdownPage {
    fn drop(&mut self) {
        cancel(&mut self.metadata_request);
        cancel(&mut self.image_request);
        self.invalidate_command();
    }
}

pub(super) fn markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"))
}

fn parse_command(node: &ast::Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
    let ast::Node::Code(code) = node else {
        return None;
    };
    if code
        .meta
        .as_ref()
        .is_some_and(|meta| !meta.trim().is_empty())
    {
        return None;
    }
    let language = code.lang.as_deref()?;
    let kind = Kind::from_marker(language)?;
    command_node(
        RUN_BLOCK,
        kind,
        &code.value,
        Some(language),
        cx.node_source(node)?,
    )
}

fn parse_inline_command(node: &ast::Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
    let ast::Node::InlineCode(code) = node else {
        return None;
    };
    let kind = Kind::from_marker(if cfg!(windows) {
        "run-powershell"
    } else {
        "run-sh"
    })?;
    command_node(RUN_INLINE, kind, &code.value, None, cx.node_source(node)?)
}

fn command_node(
    name: &'static str,
    kind: Kind,
    text: &str,
    language: Option<&str>,
    source: &str,
) -> Option<MarkdownNode> {
    if text.trim().is_empty() {
        return None;
    }
    Some(
        MarkdownNode::new(
            name,
            RunBlock {
                kind,
                command: text.to_owned(),
                language: language.map(|language| language.to_owned().into()),
            },
        )
        .text(text.to_owned())
        .markdown(source.to_owned()),
    )
}

fn blocks(source: &str) -> Vec<BlockNode> {
    parse_markdown(
        source,
        Arc::new(
            MarkdownExtensions::default()
                .block_parser(parse_command)
                .plugin(InlineCommandPlugin(None)),
        ),
    )
    .unwrap_or_default()
}

fn visit(nodes: &[BlockNode], apply: &mut impl FnMut(&BlockNode)) {
    for node in nodes {
        apply(node);
        match node {
            BlockNode::Root { children, .. }
            | BlockNode::Blockquote { children, .. }
            | BlockNode::List { children, .. }
            | BlockNode::ListItem { children, .. }
            | BlockNode::Surface { children, .. } => visit(children, apply),
            _ => {}
        }
    }
}

fn visit_commands(node: &BlockNode, mut apply: impl FnMut(usize, &RunBlock)) {
    let mut custom = |node: &MarkdownNode| {
        if let Some(run) = node.data::<RunBlock>()
            && let Some(range) = node.source_range()
        {
            apply(range.start, run);
        }
    };
    let mut paragraph = |paragraph: &Paragraph| {
        for node in paragraph
            .children()
            .iter()
            .filter_map(|inline| inline.as_custom())
        {
            custom(node);
        }
    };
    match node {
        BlockNode::Heading { children, .. } | BlockNode::Paragraph(children) => paragraph(children),
        BlockNode::Table(table) => table.rows().flatten().for_each(paragraph),
        BlockNode::Custom { node, .. } => custom(node),
        _ => {}
    }
}

fn paragraph_resources(
    paragraph: &Paragraph,
    urls: &mut BTreeSet<String>,
    images: &mut Vec<PathBuf>,
    seen_images: &mut BTreeSet<PathBuf>,
    parent: &Path,
) {
    for inline in paragraph.children() {
        for (_, mark) in inline.mark_runs() {
            if let Some(link) = &mark.link {
                urls.insert(link.url.to_string());
            }
        }
        if images.len() < MAX_MARKDOWN_IMAGES
            && let Some(image) = inline.as_image()
            && let Some(path) = local_link(parent, image.url.as_ref())
            && seen_images.insert(path.clone())
        {
            images.push(path);
        }
    }
}

fn slug(title: &str) -> String {
    title
        .chars()
        .flat_map(char::to_lowercase)
        .filter_map(|ch| match ch {
            ' ' | '\t' => Some('-'),
            '_' | '-' => Some(ch),
            value if value.is_alphanumeric() => Some(value),
            _ => None,
        })
        .collect()
}

fn decode(input: &str) -> Option<String> {
    let mut result = Vec::new();
    let mut source = input.bytes();
    while let Some(byte) = source.next() {
        if byte == b'%' {
            let high = (source.next()? as char).to_digit(16)? as u8;
            let low = (source.next()? as char).to_digit(16)? as u8;
            result.push(high << 4 | low);
        } else {
            result.push(byte);
        }
    }
    String::from_utf8(result).ok()
}

fn external(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn local_link(parent: &Path, url: &str) -> Option<PathBuf> {
    let path = decode(url.split(['?', '#']).next()?)?;
    if path.is_empty() || path.starts_with('/') || path.contains(['\\', ':', '\0']) {
        return None;
    }
    let mut parts = parent.to_owned();
    for part in Path::new(&path).components() {
        match part {
            std::path::Component::Normal(segment) => parts.push(segment),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if parts.pop() => {}
            _ => return None,
        }
    }
    Some(parts)
}

fn metadata(source: &str, scope: &FileScope, path: &Path, canceled: &AtomicBool) -> Metadata {
    let mut result = Metadata::default();
    let mut links = BTreeSet::new();
    let mut seen_images = BTreeSet::new();
    let mut anchors = BTreeMap::<String, usize>::new();
    let parent = path.parent().unwrap_or(Path::new(""));
    visit(&blocks(source), &mut |node| {
        visit_commands(node, |start, run| {
            result.commands.insert(start, run.clone());
        });
        let mut resources = |paragraph: &Paragraph| {
            paragraph_resources(
                paragraph,
                &mut links,
                &mut result.image_paths,
                &mut seen_images,
                parent,
            );
        };
        match node {
            BlockNode::Heading {
                children,
                span: Some(span),
                ..
            } => {
                let label = children
                    .children()
                    .iter()
                    .map(|text| text.text())
                    .collect::<String>();
                let base = slug(&label);
                let occurrence = anchors.entry(base.clone()).or_default();
                let slug = if *occurrence == 0 {
                    base
                } else {
                    format!("{base}-{occurrence}")
                };
                *occurrence += 1;
                result.headings.push(Heading {
                    label,
                    slug,
                    offset: span.start,
                });
                resources(children);
            }
            BlockNode::Paragraph(paragraph) => resources(paragraph),
            BlockNode::Table(table) => {
                for row in table.rows() {
                    for paragraph in row {
                        resources(paragraph);
                    }
                }
            }
            BlockNode::Definition { url, .. } => {
                links.insert(url.to_string());
            }
            _ => {}
        }
    });
    result.broken = links
        .into_iter()
        .take_while(|_| !canceled.load(Ordering::Acquire))
        .filter(|link| {
            if external(link) {
                return false;
            }
            if let Some(anchor) = link.strip_prefix('#') {
                return !anchor.is_empty()
                    && decode(anchor).is_none_or(|anchor| {
                        !result.headings.iter().any(|heading| heading.slug == anchor)
                    });
            }
            local_link(parent, link).is_none_or(|relative| scope.resolve(&relative).is_err())
        })
        .collect();
    result
}

fn load_preview_images(
    scope: &FileScope,
    paths: Vec<PathBuf>,
    previous: &PreviewImages,
    canceled: &AtomicBool,
) -> impl Iterator<Item = (PathBuf, Option<Arc<RenderImage>>)> {
    let mut remaining = MAX_MARKDOWN_IMAGE_BYTES;
    // Keep decoded memory bounded even for documents with many embedded previews.
    paths.into_iter().map_while(move |path| {
        if remaining == 0 || canceled.load(Ordering::Acquire) {
            return None;
        }
        let image = previous.get(&path).cloned().unwrap_or_else(|| {
            scope
                .change_image(&path, false)
                .ok()
                .flatten()
                .filter(|_| !canceled.load(Ordering::Acquire))
                .and_then(|source| cached_image(source, MARKDOWN_IMAGE_EDGE).ok())
                .map(|preview| preview.image)
        });
        if let Some(bytes) = image.as_ref().and_then(|image| image.as_bytes(0)) {
            remaining = remaining.checked_sub(bytes.len())?;
        }
        Some((path, image))
    })
}

impl FolderView {
    pub(super) fn ensure_markdown(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.files.markdown;
        let Some((doc, fields)) = self
            .files
            .document
            .as_ref()
            .zip(self.files.fields.as_ref())
            .filter(|(doc, _)| markdown_path(&doc.path) && doc.original().is_some())
        else {
            return;
        };
        let scope = self
            .files
            .scope
            .clone()
            .filter(|_| doc.generation == self.files.generation);
        if state.metadata_request.is_some() {
            if let Some(scope) = scope {
                self.ensure_markdown_images(scope, cx);
            }
            return;
        }
        let request = Arc::new(AtomicBool::new(false));
        state.metadata_request = Some(request.clone());
        let source = fields.editor.read(cx).value();
        let path = doc.path.clone();
        let generation = self.files.generation;
        let revision = state.revision;
        let pending = request.clone();
        let executor = cx.background_executor();
        let delay = state
            .source
            .is_some()
            .then(|| executor.timer(Duration::from_millis(120)));
        let task = executor.spawn(async move {
            if let Some(delay) = delay {
                delay.await;
            }
            (!pending.load(Ordering::Acquire)).then(|| {
                let data = scope.map(|scope| metadata(&source, &scope, &path, &pending));
                (source, data)
            })
        });
        cx.spawn(async move |view, cx| {
            let Some((source, data)) = task.await else {
                return;
            };
            let _ = view.update(cx, |this, cx| {
                if this.files.generation == generation && !request.load(Ordering::Acquire) {
                    this.files.markdown.source = Some((revision, source));
                    this.files.markdown.metadata = data;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn ensure_markdown_images(&mut self, scope: FileScope, cx: &mut Context<Self>) {
        let state = &mut self.files.markdown;
        if state.mode == Mode::Edit || state.image_request.is_some() {
            return;
        }
        let Some(metadata) = &state.metadata else {
            return;
        };
        let request = Arc::new(AtomicBool::new(false));
        state.image_request = Some(request.clone());
        let paths = &metadata.image_paths;
        if paths.is_empty() {
            state.replace_images(PreviewImages::new(), cx);
            return;
        }
        if paths.len() == state.images.len()
            && paths.iter().all(|path| state.images.contains_key(path))
        {
            return;
        }
        let paths = paths.clone();
        let previous = state.images.clone();
        // Keep cached images visible during edits until their replacements are ready.
        let incremental = previous.is_empty();
        let pending = request.clone();
        let (send, receive) = async_channel::bounded(1);
        cx.background_executor()
            .spawn(async move {
                let mut batch = PreviewImages::new();
                for (path, image) in load_preview_images(&scope, paths, &previous, &pending) {
                    batch.insert(path, image);
                    if incremental
                        && send.is_empty()
                        && send.send(std::mem::take(&mut batch)).await.is_err()
                    {
                        return;
                    }
                }
                if !batch.is_empty() {
                    let _ = send.send(batch).await;
                }
            })
            .detach();
        cx.spawn(async move |view, cx| {
            while let Ok(batch) = receive.recv().await {
                if request.load(Ordering::Acquire) {
                    return;
                }
                let _ = view.update(cx, |this, cx| {
                    let state = &mut this.files.markdown;
                    if incremental {
                        Arc::make_mut(&mut state.images).extend(batch);
                    } else {
                        state.replace_images(batch, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn markdown_document(
        &self,
        doc: &Document,
        editor: AnyElement,
        w: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        if !markdown_path(&doc.path) {
            return editor;
        }
        let state = &self.files.markdown;
        let wide = w.viewport_size().width >= px(1060.);
        let visible_mode = state.mode.visible(w);
        let edit = visible_mode != Mode::Preview;
        let preview = visible_mode != Mode::Edit;
        let mut top = Toolbar::new("files-markdown-tools")
            .aria_label(message("files_md_format_tools"))
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted);
        for (id, key, mode) in [
            ("files-md-edit", "files_md_edit", Mode::Edit),
            ("files-md-preview", "files_md_preview", Mode::Preview),
            ("files-md-split", "files_md_split", Mode::Split),
        ] {
            if mode == Mode::Split && !wide {
                continue;
            }
            top = top.child(
                Button::new(id)
                    .small()
                    .ghost()
                    .label(message(key))
                    .selected(mode == visible_mode)
                    .toggled(mode == visible_mode)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.files.markdown.mode = mode;
                        if mode.visible(w) != Mode::Split {
                            this.focus_file_document(w, cx);
                        }
                        cx.notify();
                    })),
            );
        }
        top = self.markdown_edit_tools(top, edit, cx);
        let outline = cx.entity().downgrade();
        let broken_links = outline.clone();
        let generation = self.files.generation;
        let revision = state.revision;
        let has_broken_links = state
            .metadata
            .as_ref()
            .is_some_and(|data| !data.broken.is_empty());
        // Both triggers stay in the toolbar while background metadata is pending.
        top = top
            .child(div().flex_1())
            .child(
                file_icon_button(
                    "files-md-outline",
                    "files_md_outline",
                    assets::IconName::ListTree,
                )
                .small()
                .disabled(
                    state
                        .metadata
                        .as_ref()
                        .is_none_or(|data| data.headings.is_empty()),
                )
                .on_click(|_, _, _| {})
                .dropdown_menu(move |mut menu, w, cx| {
                    let Some(entity) = outline.upgrade() else {
                        return menu;
                    };
                    if let Some(data) = &entity.read(cx).files.markdown.metadata {
                        for heading in &data.headings {
                            let entity = outline.clone();
                            let offset = heading.offset;
                            menu = menu.item(PopupMenuItem::new(heading.label.clone()).on_click(
                                move |_, w, cx| {
                                    let _ = entity.update(cx, |this, cx| {
                                        if this.files.generation == generation
                                            && this.files.markdown.revision == revision
                                        {
                                            this.goto_markdown_offset(offset, w, cx);
                                        }
                                    });
                                },
                            ));
                        }
                    }
                    menu.label(message("files_md_outline"))
                        .max_w((w.viewport_size().width - px(32.)).min(px(440.)))
                        .max_h((w.viewport_size().height * 0.55).min(px(330.)))
                        .scrollable(true)
                }),
            )
            .child(
                file_icon_button(
                    "files-md-broken",
                    "files_md_broken",
                    assets::IconName::Link2Off,
                )
                .small()
                .disabled(!has_broken_links)
                .when(has_broken_links, |button| {
                    button
                        .label(message("files_md_broken"))
                        .text_color(cx.theme().danger_foreground)
                })
                .on_click(|_, _, _| {})
                .dropdown_menu(move |mut menu, w, cx| {
                    let Some(entity) = broken_links.upgrade() else {
                        return menu;
                    };
                    if let Some(data) = &entity.read(cx).files.markdown.metadata {
                        for url in &data.broken {
                            menu = menu.item(PopupMenuItem::label(url.clone()));
                        }
                    }
                    menu.label(message("files_md_broken"))
                        .max_w((w.viewport_size().width - px(32.)).min(px(440.)))
                        .max_h((w.viewport_size().height * 0.55).min(px(330.)))
                        .scrollable(true)
                }),
            );
        let panel = div()
            .id("files-markdown")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(top);
        let mut body = div().flex().flex_1().min_w_0().min_h_0();
        if edit {
            body = body.child(self.markdown_editor(editor, w, cx));
        }
        if preview {
            let owner = cx.entity().downgrade();
            let links = owner.clone();
            let (revision, source) = state.source.clone().unwrap_or_default();
            let generation = self.files.generation;
            let scoped = doc.generation == generation && self.files.scope.is_some();
            let commands = (scoped && revision == state.revision && state.metadata.is_some())
                .then_some(PreviewCommand {
                    owner,
                    generation,
                    revision,
                });
            let images = state.images.clone();
            let parent_path = doc.path.parent().unwrap_or(Path::new("")).to_path_buf();
            let copy_code = || {
                let label = message("files_md_copy_code");
                Clipboard::new("files-md-copy-code")
                    .small()
                    .tooltip(label.clone())
                    .accessibility_label(label)
            };
            let theme = cx.theme();
            let rounded = StyleRefinement::default().rounded(theme.semantic_tokens().radius.md);
            let mut code_block = rounded.clone().pt(px(36.));
            let mut table = rounded;
            table.overflow.x = Some(Overflow::Scroll);
            let mut table_cell = StyleRefinement::default();
            if !crate::ui::preview::wrapping(cx) {
                code_block.overflow.x = Some(Overflow::Scroll);
                code_block = code_block.whitespace_nowrap();
                table_cell = table_cell.whitespace_nowrap();
            }
            let style = TextViewStyle::from_theme(&gpui_kit::base::Theme::global(cx))
                .with_link(theme.link)
                .with_code_background(theme.muted)
                .with_code_block(code_block)
                .with_table(table)
                .with_table_cell(table_cell)
                .with_table_head(
                    StyleRefinement::default()
                        .bg(theme.table_head)
                        .text_color(theme.table_head_foreground),
                )
                .with_table_row_hover(theme.table_hover);
            let text = TextView::markdown("files-preview-text", source)
                .style(style)
                .track_focus(self.files.preview_focus())
                .scrollable(true)
                .with_estimated_block_height(px(40.))
                .code_block_actions(move |block, _, cx| {
                    h_flex()
                        .gap_1()
                        .items_center()
                        .when_some(block.lang().filter(|lang| !lang.is_empty()), |row, lang| {
                            row.child(
                                Label::new(lang)
                                    .max_w(px(100.))
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground),
                            )
                        })
                        .child(copy_code().value(block.code()))
                })
                .image_source(move |url| {
                    local_link(&parent_path, url.as_ref())
                        .and_then(|path| images.get(&path).and_then(Option::as_ref))
                        .map_or_else(
                            || ImageSource::Custom(Arc::new(|_, _| None)),
                            |image| ImageSource::Render(image.clone()),
                        )
                })
                .on_link_click(move |url, _, w, cx| {
                    let _ = links.update(cx, |this, cx| {
                        if (scoped || external(url.as_str()))
                            && this.files.generation == generation
                            && this.files.markdown.revision == revision
                        {
                            this.follow_markdown_link(url.as_str(), w, cx);
                        }
                    });
                })
                .plugin(InlineCommandPlugin(commands.clone()))
                .markdown_block_parser(parse_command)
                .markdown_block_renderer(RUN_BLOCK, move |node, _, cx| {
                    let view = div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().muted);
                    let Some(start) = node.source_range().map(|range| range.start) else {
                        return view
                            .child(code_text("files-md-code", node.as_text(), cx))
                            .into_any_element();
                    };
                    let view = view.id(("files-md-block", start));
                    let copied = node.clone();
                    let run = node.data::<RunBlock>();
                    let actions = h_flex()
                        .gap_1()
                        .when_some(run.and_then(|run| run.language.clone()), |row, language| {
                            row.child(
                                Label::new(language)
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground),
                            )
                        })
                        .child(div().flex_1())
                        .when_some(commands.as_ref(), |row, action| {
                            row.child(action.button(start, node).small())
                        })
                        .child(
                            copy_code().value_fn(move |_, _| copied.as_text().to_owned().into()),
                        );
                    let view = if let Some(action) = &commands
                        && let Some(run) = run
                    {
                        let menu_owner = action.owner.clone();
                        let for_menu = run.clone();
                        context_menu::attach(view, move |menu, _, _| {
                            let for_menu = for_menu.clone();
                            menu.item(context_menu::target_item(
                                message("files_command_view"),
                                true,
                                menu_owner.clone(),
                                move |this, w, cx| {
                                    this.view_command(
                                        generation,
                                        revision,
                                        start,
                                        for_menu.clone(),
                                        w,
                                        cx,
                                    )
                                },
                            ))
                        })
                    } else {
                        view
                    };
                    view.child(actions)
                        .child(code_text("files-md-code", node.as_text(), cx))
                        .into_any_element()
                });
            body = body.child(
                div()
                    .id("files-preview")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .px_5()
                    .py_4()
                    .when(edit, |pane| {
                        pane.border_l_1().border_color(cx.theme().border)
                    })
                    .child(div().size_full().max_w(px(680.)).mx_auto().child(text)),
            );
        }
        panel.child(body).into_any_element()
    }

    fn goto_markdown_offset(&mut self, offset: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.files.markdown.show_editor(w);
        let source = self.files.editor().read(cx).value();
        if let Some(before) = source.get(..offset) {
            let line = before.bytes().filter(|&byte| byte == b'\n').count();
            self.files.editor().update(cx, |editor, cx| {
                editor.set_cursor_position(Position::new(line as u32, 0), w, cx)
            });
            let editor = self.files.editor().clone();
            w.on_next_frame(move |w, cx| {
                editor.update(cx, |state, cx| state.focus(w, cx));
            });
        }
        cx.notify();
    }

    fn follow_markdown_link(&mut self, url: &str, w: &mut Window, cx: &mut Context<Self>) {
        if external(url) {
            cx.open_url(url);
            return;
        }
        if let Some(anchor) = url.strip_prefix('#') {
            if let Some(offset) = decode(anchor).and_then(|slug| {
                self.files
                    .markdown
                    .metadata
                    .as_ref()?
                    .headings
                    .iter()
                    .find(|heading| heading.slug == slug)
                    .map(|heading| heading.offset)
            }) {
                self.goto_markdown_offset(offset, w, cx);
            }
            return;
        }
        if let Some(path) = self
            .files
            .document
            .as_ref()
            .and_then(|doc| local_link(doc.path.parent()?, url))
        {
            self.navigate_file(path, None, w, cx);
        } else {
            self.files.notice = Some(message("files_md_broken"));
            cx.notify();
        }
    }

    fn view_command(
        &mut self,
        generation: u64,
        revision: u64,
        start: usize,
        block: RunBlock,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if generation != self.files.generation
            || revision != self.files.markdown.revision
            || self.file_navigation_busy()
            || self
                .files
                .markdown
                .metadata
                .as_ref()
                .and_then(|data| data.commands.get(&start))
                != Some(&block)
        {
            return false;
        }
        let Some((scope, doc)) = self
            .files
            .scope
            .clone()
            .zip(self.files.document.as_ref())
            .filter(|(_, doc)| doc.generation == generation)
        else {
            return false;
        };
        let Some(original) = doc.original().cloned() else {
            return false;
        };
        let snapshot = match CommandSnapshot::new(scope, doc.path.clone(), original, start, block) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.files.notice = Some(failed(error));
                cx.notify();
                return true;
            }
        };
        let cancel_focus = cx.focus_handle().tab_stop(true);
        let initial = std::cell::Cell::new(true);
        let initial_focus = cancel_focus.clone();
        let running = Arc::new(AtomicBool::new(false));
        self.files.markdown.running = running.clone();
        let valid = Arc::new(AtomicBool::new(true));
        self.files.markdown.valid = Some(valid.clone());
        let owner = cx.entity().downgrade();
        let view = cx.new(|cx| CommandDialog {
            snapshot,
            generation,
            revision,
            owner,
            cancel_focus,
            running: running.clone(),
            valid,
            source_scroll: ScrollHandle::new(),
            status: None,
            finished: false,
            execute_focus: cx.focus_handle().tab_stop(true),
        });
        let width = (w.viewport_size().width - px(32.)).clamp(px(260.), px(680.));
        w.open_alert_dialog(cx, move |dialog, w, cx| {
            if initial.replace(false) {
                initial_focus.focus(w, cx);
            }
            let command_dialog = view.clone();
            dialog
                .title(
                    div()
                        .id("files-command-title")
                        .role(Role::Heading)
                        .aria_level(2)
                        .aria_label(message("files_command_view"))
                        .child(message("files_command_view")),
                )
                .width(width)
                .child(view.clone())
                .footer(view.read(cx).actions(&view))
                .on_ok(move |_, w, cx| {
                    // GPUI routes Enter here before the focused button can handle it.
                    if command_dialog.read(cx).execute_focus.is_focused(w) {
                        command_dialog.update(cx, |dialog, cx| dialog.execute(w, cx));
                        w.refresh();
                    }
                    false
                })
                .on_cancel({
                    let running = running.clone();
                    move |_, _, _| !running.load(Ordering::Acquire)
                })
        });
        true
    }
}

struct CommandSnapshot {
    scope: FileScope,
    document: DirectoryEntry,
    original: TextDocument,
    directory: PathBuf,
    cwd: PathBuf,
    identity: FileIdentity,
    start: usize,
    run: RunBlock,
}

impl CommandSnapshot {
    fn new(
        scope: FileScope,
        path: PathBuf,
        original: TextDocument,
        start: usize,
        run: RunBlock,
    ) -> io::Result<Self> {
        let directory = path.parent().unwrap_or(Path::new("")).to_owned();
        Ok(Self {
            cwd: scope.resolve(&directory)?,
            identity: scope.directory_identity(&directory)?,
            document: scope.entry(&path)?,
            scope,
            directory,
            original,
            start,
            run,
        })
    }
}

struct CommandDialog {
    snapshot: CommandSnapshot,
    generation: u64,
    revision: u64,
    owner: WeakEntity<FolderView>,
    cancel_focus: FocusHandle,
    execute_focus: FocusHandle,
    running: Arc<AtomicBool>,
    valid: Arc<AtomicBool>,
    source_scroll: ScrollHandle,
    status: Option<SharedString>,
    finished: bool,
}

impl Drop for CommandDialog {
    fn drop(&mut self) {
        self.valid.store(false, Ordering::Release);
        self.running.store(false, Ordering::Release);
    }
}

fn current_block(source: &str, start: usize) -> Option<RunBlock> {
    let mut result = None;
    visit(&blocks(source), &mut |node| {
        visit_commands(node, |offset, run| {
            if offset == start {
                result = Some(run.clone());
            }
        });
    });
    result
}

impl CommandDialog {
    fn execute(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.finished
            || self.running.load(Ordering::Acquire)
            || !self.valid.load(Ordering::Acquire)
        {
            return;
        }
        let Some(folder) = self.owner.upgrade() else {
            return;
        };
        let folder = folder.read(cx);
        let snapshot = &self.snapshot;
        let current = folder
            .files
            .scope
            .as_ref()
            .zip(folder.files.document.as_ref())
            .filter(|(_, document)| {
                folder.files.generation == self.generation
                    && document.path == snapshot.document.path
                    && document.generation == self.generation
            });
        let Some((scope, document)) = current else {
            self.status = Some(message("files_stale"));
            cx.notify();
            return;
        };
        if folder.files.markdown.revision != self.revision {
            let run = current_block(
                folder.files.editor().read(cx).value().as_str(),
                snapshot.start,
            );
            let Some((run, original)) = run.zip(document.original().cloned()) else {
                self.finished = true;
                self.status = Some(message("files_command_changed"));
                cx.notify();
                return;
            };
            let updated = match CommandSnapshot::new(
                scope.clone(),
                document.path.clone(),
                original,
                snapshot.start,
                run,
            ) {
                Ok(updated) => updated,
                Err(error) => {
                    self.finished = true;
                    self.status = Some(failed(error));
                    cx.notify();
                    return;
                }
            };
            self.revision = folder.files.markdown.revision;
            let changed = updated.run != snapshot.run
                || updated.identity != snapshot.identity
                || updated.cwd != snapshot.cwd
                || !updated.original.same_snapshot(&snapshot.original);
            self.snapshot = updated;
            if changed {
                self.status = Some(message("files_command_changed"));
                cx.notify();
                return;
            }
        }
        if !claim_run(&self.running, &self.valid) {
            return;
        }
        self.status = Some(message("files_command_launching"));
        let snapshot = &self.snapshot;
        let valid = self.valid.clone();
        let scope = snapshot.scope.clone();
        let path = snapshot.document.clone();
        let original = snapshot.original.clone();
        let directory = snapshot.directory.clone();
        let cwd = snapshot.cwd.clone();
        let identity = snapshot.identity;
        let run = snapshot.run.clone();
        let close_prompt = message("files_command_terminal_close");
        let task = cx.background_executor().spawn(async move {
            let disk = scope.text(&path.path)?;
            if !valid.load(Ordering::Acquire) {
                return Ok(Execution::Stale);
            }
            if !path.is_current(&scope)?
                || disk
                    .as_ref()
                    .is_none_or(|doc| !doc.same_snapshot(&original))
            {
                return Ok(Execution::DocumentChanged(disk));
            }
            let fresh_path = scope.resolve(&directory)?;
            let fresh_identity = scope.directory_identity(&directory)?;
            if fresh_path != cwd || fresh_identity != identity {
                return Ok(Execution::DirectoryChanged(fresh_path, fresh_identity));
            }
            if !valid.load(Ordering::Acquire) {
                return Ok(Execution::Stale);
            }
            Ok::<_, io::Error>(
                match document_command::open_terminal(
                    run.kind,
                    &run.command,
                    &cwd,
                    close_prompt.as_str(),
                ) {
                    Ok(()) => Execution::Launched,
                    Err(error) => Execution::LaunchFailed(error),
                },
            )
        });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.running.store(false, Ordering::Release);
                this.finished = true;
                this.status = Some(match result {
                    Ok(Execution::DirectoryChanged(cwd, identity)) => {
                        this.snapshot.cwd = cwd;
                        this.snapshot.identity = identity;
                        this.finished = false;
                        message("files_command_changed")
                    }
                    Ok(Execution::DocumentChanged(Some(latest))) => {
                        this.finished = !this.refresh_snapshot(latest, w, cx);
                        message("files_command_changed")
                    }
                    Ok(Execution::DocumentChanged(None) | Execution::Stale) => {
                        message("files_command_changed")
                    }
                    Ok(Execution::Launched) => {
                        w.close_dialog(cx);
                        return;
                    }
                    Ok(Execution::LaunchFailed(error)) => {
                        format!("{}\n{error}", message("files_command_launch_failed")).into()
                    }
                    Err(error) => failed(error),
                });
                w.refresh();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh_snapshot(
        &mut self,
        latest: TextDocument,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let path = self.snapshot.document.path.clone();
        let start = self.snapshot.start;
        let generation = self.generation;
        let Some(run) = current_block(&latest.text, start) else {
            return false;
        };
        let owner = self.owner.clone();
        let updated = owner
            .update(cx, |folder, cx| {
                let document = folder.files.document.as_ref()?;
                if generation != folder.files.generation
                    || document.path != path
                    || folder.files.dirty(cx)
                {
                    return None;
                }
                let scope = folder.files.scope.clone()?;
                let snapshot =
                    CommandSnapshot::new(scope, path, latest.clone(), start, run).ok()?;
                let text = latest.text.clone();
                folder.files.document.as_mut()?.content = Arc::new(DocumentContent::Text(latest));
                folder.load_editor_text(text, None, w, cx);
                cx.notify();
                Some((snapshot, folder.files.markdown.revision))
            })
            .ok()
            .flatten();
        if let Some((snapshot, revision)) = updated {
            self.snapshot = snapshot;
            self.revision = revision;
            true
        } else {
            false
        }
    }
}

fn claim_run(running: &AtomicBool, valid: &AtomicBool) -> bool {
    valid.load(Ordering::Acquire)
        && running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
}

enum Execution {
    Stale,
    DocumentChanged(Option<TextDocument>),
    DirectoryChanged(PathBuf, FileIdentity),
    Launched,
    LaunchFailed(io::Error),
}

#[cfg(test)]
#[path = "markdown_tests.rs"]
mod tests;

fn code_text(id: &'static str, text: &str, cx: &App) -> impl IntoElement {
    let mut visible = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() && !matches!(ch, '\n' | '\t')
            || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            visible.extend(ch.escape_default());
        } else {
            visible.push(ch);
        }
    }
    Label::new(visible)
        .id(id)
        .font_family(cx.theme().mono_font_family.clone())
        .text_sm()
}

impl Render for CommandDialog {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let command_height = (w.viewport_size().height * 0.22).max(px(42.));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(Label::new(
                t!(
                    "files_command_permission",
                    interpreter = self.snapshot.run.kind.name()
                )
                .into_owned(),
            ))
            .child(Label::new(path_label(&self.snapshot.cwd)))
            .child(
                div()
                    .relative()
                    .child(
                        div()
                            .id("files-command-text")
                            .max_h(command_height)
                            .track_scroll(&self.source_scroll)
                            .overflow_scroll()
                            .child(code_text(
                                "files-command-source",
                                &self.snapshot.run.command,
                                cx,
                            )),
                    )
                    .scrollbar(&self.source_scroll, ScrollbarAxis::Both),
            )
            .when_some(self.status.clone(), |d, status| {
                d.child(
                    div()
                        .id("files-command-status")
                        .role(Role::Status)
                        .aria_label(status.clone())
                        .child(status),
                )
            })
    }
}

impl CommandDialog {
    fn actions(&self, view: &Entity<Self>) -> Toolbar {
        let running = self.running.load(Ordering::Acquire);
        let execute = view.downgrade();
        Toolbar::new("files-command-actions")
            .aria_label(message("files_command_view"))
            .flex()
            .flex_wrap()
            .gap_2()
            .justify_end()
            .child(
                button(
                    "files-command-close",
                    if self.finished {
                        "files_close"
                    } else {
                        "diff_cancel"
                    },
                )
                .track_focus(&self.cancel_focus)
                .disabled(running)
                .on_click(|_, w, cx| w.close_dialog(cx)),
            )
            .child(
                button("files-command-execute", "files_command_execute")
                    .track_focus(&self.execute_focus)
                    .disabled(running || self.finished || !self.valid.load(Ordering::Acquire))
                    .on_click(move |_, w, cx| {
                        let _ = execute.update(cx, |this, cx| this.execute(w, cx));
                        w.refresh();
                    }),
            )
    }
}
