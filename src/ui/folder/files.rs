use super::changes::{ChangeStatus, Node};
use super::*;
use crate::{
    files::{
        DirectoryEntry, EntryKind, FilePreview, FileScope, ListedEntry, SearchHit, TextDocument,
        svg_path,
    },
    ui::{context_menu, diff::syntax, preview::cached_image, theme},
};
use gpui_kit::{
    base::Toolbar,
    component::{
        Disableable, Selectable, WindowExt, h_flex,
        input::{
            Copy, Cut, Editor, EditorState, IndentInline, Input, InputEditsEvent, OutdentInline,
            Paste, Position, Search, Undo,
        },
        label::Label,
        scroll::ScrollableElement,
        v_flex,
    },
};
use std::{cell::RefCell, io, rc::Rc};

mod ignore;
mod ignore_completion;
mod image_preview;
mod inline_blame;
mod markdown;
mod search;

use image_preview::SvgView;
use search::SearchPage;

type AfterSave = Box<dyn FnOnce(&mut FolderView, &mut Window, &mut Context<FolderView>)>;

#[derive(Clone, Eq, PartialEq)]
struct Source {
    root: PathBuf,
    worktrees: Vec<Worktree>,
}

struct Fields {
    editor: Entity<EditorState>,
    tree_focus: FocusHandle,
    preview_focus: FocusHandle,
    markdown_focus: FocusHandle,
    markdown_format_focus: FocusHandle,
}

struct Document {
    path: PathBuf,
    generation: u64,
    content: Arc<DocumentContent>,
}

enum DocumentContent {
    Text(TextDocument),
    Image(Arc<RenderImage>, (u32, u32)),
    Large(Option<Vec<syntax::PreviewLine>>, Option<(usize, usize)>),
    External(&'static str),
}

impl Document {
    fn original(&self) -> Option<&TextDocument> {
        self.content.original()
    }

    fn has_svg_preview(&self) -> bool {
        svg_path(&self.path)
            && matches!(
                self.content.as_ref(),
                DocumentContent::Text(_) | DocumentContent::Large(..)
            )
    }
}

impl DocumentContent {
    fn same_snapshot(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => a.same_snapshot(b),
            (Self::Image(a, _), Self::Image(b, _)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    fn original(&self) -> Option<&TextDocument> {
        match self {
            Self::Text(document) => Some(document),
            _ => None,
        }
    }

    fn read(scope: &FileScope, path: &Path, cancel: &AtomicBool) -> io::Result<Arc<Self>> {
        let content = match scope.preview(path)? {
            FilePreview::Text(document) => Self::Text(document),
            FilePreview::Image(source) => {
                if cancel.load(Ordering::Acquire) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                match cached_image(source, crate::ui::preview::IMAGE_EDGE) {
                    Ok(preview) => Self::Image(preview.image, preview.size),
                    Err(err) if err.kind() == io::ErrorKind::FileTooLarge => {
                        Self::External("files_image_large")
                    }
                    Err(_) => Self::External("files_image_invalid"),
                }
            }
            FilePreview::Large(excerpt) => Self::Large(
                excerpt.and_then(|text| syntax::preview(path, &text, cancel)),
                None,
            ),
            FilePreview::External => Self::External("files_external"),
            FilePreview::ImageTooLarge => Self::External("files_image_large"),
        };
        Ok(Arc::new(content))
    }
}

#[derive(Default)]
pub(super) struct FilesPage {
    source: Option<Source>,
    scope: Option<FileScope>,
    generation: u64,
    scope_request: u64,
    scope_loading: bool,
    fields: Option<Fields>,
    dirs: BTreeMap<PathBuf, Vec<ListedEntry>>,
    expanded: BTreeSet<PathBuf>,
    loading: BTreeMap<PathBuf, u64>,
    directory_request: u64,
    directory_cancel: Arc<AtomicBool>,
    expanding: Option<Arc<AtomicBool>>,
    git_changes: BTreeMap<PathBuf, Arc<Node>>,
    changed_only: bool,
    rows: Vec<(usize, ListedEntry)>,
    cursor: usize,
    tree_hidden: bool,
    tree_scroll: Option<UniformListScrollHandle>,
    open: Option<(PathBuf, Option<SearchHit>)>,
    read: Option<Arc<AtomicBool>>,
    document: Option<Document>,
    inline_blame: inline_blame::InlineBlame,
    editor_unwrapped: bool,
    image_zoom: crate::ui::preview::image_view::ImageZoom,
    image_expanded: bool,
    image_neighbors: [Option<PathBuf>; 2],
    svg_view: SvgView,
    writing: bool,
    retry: Option<(FileAction, Option<ExpectedFile>, String)>,
    notice: Option<SharedString>,
    search: SearchPage,
    markdown: markdown::MarkdownPage,
    markdown_selection: Option<std::ops::Range<usize>>,
    ignore: ignore::IgnorePage,
}

impl Drop for FilesPage {
    fn drop(&mut self) {
        self.directory_cancel.store(true, Ordering::Release);
        self.stop_expansion();
        cancel(&mut self.read);
        if let SvgView::Loading(request) = &self.svg_view {
            request.store(true, Ordering::Release);
        }
    }
}

fn cancel(request: &mut Option<Arc<AtomicBool>>) {
    if let Some(request) = request.take() {
        request.store(true, Ordering::Release);
    }
}

fn git_status(changes: &BTreeMap<PathBuf, Arc<Node>>, path: &Path) -> Option<ChangeStatus> {
    path.ancestors()
        .find_map(|root| {
            let outline = changes.get(root)?;
            outline.status_at(path.strip_prefix(root).ok()?)
        })
        .or_else(|| {
            // A workspace folder can also be an ancestor of a changed worktree.
            let (root, _) = changes.range(path.to_owned()..).next()?;
            root.starts_with(path).then_some(ChangeStatus::Directory)
        })
}

fn button(id: &'static str, key: &'static str) -> Button {
    Button::new(id).small().outline().label(message(key))
}

fn file_icon_button(id: &'static str, key: &'static str, icon: assets::IconName) -> Button {
    Button::new(id)
        .ghost()
        .icon(icon)
        .accessibility_label(message(key))
        .tooltip(message(key))
}

fn path_label(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn failed(error: impl std::fmt::Display) -> SharedString {
    format!("{}\n{error}", message("files_failed")).into()
}

fn editor_soft_wrap(text: &str) -> bool {
    // GPUI measures every line on the UI thread when wrapping. Font fallback is costlier.
    text.len() <= 1024 || (text.len() <= 8 * 1024 && text.is_ascii())
}

impl FilesPage {
    fn set_document(&mut self, document: Option<Document>, cx: &mut App) {
        self.clear_inline_blame(cx);
        self.set_svg_view(SvgView::Source, cx);
        self.image_zoom = Default::default();
        if let Some(previous) = std::mem::replace(&mut self.document, document)
            && let DocumentContent::Image(image, _) = previous.content.as_ref()
        {
            let image = image.clone();
            cx.defer(move |cx| cx.drop_image(image, None));
        }
        self.refresh_image_neighbors(None);
        if !self.document.as_ref().is_some_and(|doc| {
            doc.has_svg_preview() || matches!(&*doc.content, DocumentContent::Image(..))
        }) {
            self.image_expanded = false;
        }
        self.sync_ignore_completion(cx);
    }

    fn editor(&self) -> &Entity<EditorState> {
        &self.fields.as_ref().expect("file page initialized").editor
    }

    fn tree_focus(&self) -> &FocusHandle {
        &self
            .fields
            .as_ref()
            .expect("file page initialized")
            .tree_focus
    }

    fn preview_focus(&self) -> &FocusHandle {
        &self
            .fields
            .as_ref()
            .expect("file page initialized")
            .preview_focus
    }

    fn dirty(&self, cx: &App) -> bool {
        self.document
            .as_ref()
            .and_then(Document::original)
            .zip(self.fields.as_ref())
            .is_some_and(|(original, fields)| {
                let editor = fields.editor.read(cx);
                let text = editor.text();
                let mut rest = original.text.as_str();
                !text.chunks().all(|chunk| {
                    rest.strip_prefix(chunk).is_some_and(|suffix| {
                        rest = suffix;
                        true
                    })
                }) || !rest.is_empty()
            })
    }

    fn showing_svg(&self) -> bool {
        !matches!(self.svg_view, SvgView::Source)
    }

    fn reset_tree(&mut self) {
        self.stop_expansion();
        std::mem::take(&mut self.directory_cancel).store(true, Ordering::Release);
        self.dirs.clear();
        self.expanded.clear();
        self.loading.clear();
        self.git_changes.clear();
        self.rows.clear();
        self.image_neighbors = Default::default();
        self.cursor = 0;
    }

    fn rebuild_tree(&mut self) {
        self.refresh_image_neighbors(None);
        let current = self
            .rows
            .get(self.cursor)
            .map(|(_, row)| row.entry.path.clone());
        self.rows.clear();
        let Some(root) = self.dirs.get(Path::new("")) else {
            return;
        };
        let mut cursor = None;
        let mut stack = vec![(0, root.iter())];
        while let Some((depth, entries)) = stack.last_mut() {
            let Some(entry) = entries.next() else {
                stack.pop();
                continue;
            };
            let depth = *depth;
            let path = &entry.entry.path;
            if self.changed_only && git_status(&self.git_changes, path).is_none() {
                continue;
            }
            if current.as_ref() == Some(path) {
                cursor = Some(self.rows.len());
            }
            self.rows.push((depth, entry.clone()));
            if self.expanded.contains(path)
                && let Some(children) = self.dirs.get(path)
            {
                stack.push((depth + 1, children.iter()));
            }
        }
        self.cursor = cursor.unwrap_or_else(|| self.cursor.min(self.rows.len().saturating_sub(1)));
    }

    pub(super) fn stop_expansion(&mut self) {
        cancel(&mut self.expanding);
    }

    fn finish_directory_reads(
        &mut self,
        generation: u64,
        request: u64,
        results: Vec<(PathBuf, io::Result<Vec<ListedEntry>>)>,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        let mut completed = false;
        let mut updated = false;
        for (path, result) in results {
            if self.loading.get(&path) != Some(&request) {
                continue;
            }
            self.loading.remove(&path);
            completed = true;
            match result {
                Ok(entries) => {
                    self.dirs.insert(path, entries);
                    updated = true;
                }
                Err(error) => self.notice = Some(failed(error)),
            }
        }
        if updated {
            self.rebuild_tree();
        }
        completed
    }
}

impl FolderView {
    fn setup_files(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.files.fields.is_some() {
            return;
        }
        let markdown_focus = cx.focus_handle();
        let editor = cx.new(|cx| {
            let mut editor = crate::ui::preview::editor(w, cx)
                .line_number(true)
                .context_menu(false);
            editor.set_selection_focus(Some(markdown_focus.clone()), cx);
            editor
        });
        cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.refresh_inline_blame(true, cx);
                this.files.markdown.edited();
                if this.files.notice.as_ref() == Some(&message("files_saved")) {
                    this.files.notice = None;
                }
                if this.files.ignore.expanded() {
                    this.test_ignore(cx);
                } else {
                    this.files.ignore.edited();
                }
                cx.notify();
            } else if this.files.markdown_selection.is_some()
                && matches!(event, InputEvent::Focus | InputEvent::Blur)
            {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe_in(&editor, w, |_, editor, event: &InputEditsEvent, w, cx| {
            let [(edit, _)] = event.edits() else { return };
            let state = editor.read(cx);
            if edit.new_end_byte == edit.start_byte
                && edit.old_end_byte > edit.start_byte
                && state.cursor() == edit.start_byte
                && state.lsp().completion_provider.is_some()
                && state.focus_handle(cx).is_focused(w)
            {
                editor.update(cx, |state, cx| state.show_completions(w, cx));
            }
        })
        .detach();
        cx.observe(&editor, |this, editor, cx| {
            this.files.sync_inline_blame(cx);
            let selection = editor.read(cx).selected_range();
            let selection = (!selection.is_empty()).then_some(selection);
            if selection != this.files.markdown_selection {
                this.files.markdown_selection = selection;
                if this
                    .files
                    .document
                    .as_ref()
                    .is_some_and(|doc| markdown::markdown_path(&doc.path))
                {
                    cx.notify();
                }
            }
        })
        .detach();
        self.files.fields = Some(Fields {
            editor,
            tree_focus: cx.focus_handle().tab_stop(true),
            preview_focus: cx.focus_handle().tab_stop(true),
            markdown_focus,
            markdown_format_focus: cx.focus_handle().tab_stop(true),
        });
        cx.on_release(|view, cx| {
            view.files.set_document(None, cx);
            view.files.markdown.invalidate(cx);
        })
        .detach();
        self.files.tree_scroll = Some(UniformListScrollHandle::new());
        self.setup_search(w, cx);
    }

    pub(in crate::ui) fn file_navigation_busy(&self) -> bool {
        self.files.writing || self.files.markdown.running()
    }

    pub(in crate::ui) fn files_need_confirmation(&self, cx: &App) -> bool {
        self.files.dirty(cx)
    }

    pub(in crate::ui) fn invalidate_files(&mut self, cx: &mut Context<Self>) {
        self.files.generation = self.files.generation.wrapping_add(1);
        self.files.scope_request = self.files.scope_request.wrapping_add(1);
        self.files.scope = None;
        self.files.source = None;
        self.files.scope_loading = false;
        self.files.open = None;
        self.files.retry = None;
        self.files.reset_tree();
        cancel(&mut self.files.read);
        self.files.set_svg_view(SvgView::Source, cx);
        self.files.clear_inline_blame(cx);
        self.files.search.invalidate();
        self.files.markdown.invalidate(cx);
        self.files.ignore.invalidate();
        if self.files.dirty(cx) {
            self.files.sync_ignore_completion(cx);
            self.files.notice = Some(message("files_stale"));
        } else {
            self.files.set_document(None, cx);
            self.files.notice = None;
        }
        cx.notify();
    }

    fn source_for_files(&self) -> Source {
        let root = self
            .scope
            .and_then(|i| self.members.get(i).filter(|member| member.present))
            .map_or(&self.root, |member| &member.tree.root_path)
            .clone();
        let mut worktrees = self
            .members
            .iter()
            .filter(|m| m.present)
            .map(|m| m.tree.clone())
            .collect::<Vec<_>>();
        worktrees.sort();
        Source { root, worktrees }
    }

    fn ensure_files_scope(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.setup_files(w, cx);
        let source = self.source_for_files();
        if self.files.source.as_ref() == Some(&source) {
            return;
        }
        self.files.stop_expansion();
        if self
            .files
            .source
            .as_ref()
            .is_none_or(|old| old.root != source.root)
        {
            self.invalidate_files(cx);
        }
        self.files.source = Some(source.clone());
        self.sync_files_git_status();
        self.files.scope_loading = true;
        self.files.scope_request = self.files.scope_request.wrapping_add(1);
        let request = self.files.scope_request;
        let queue = self.queue.clone();
        let task = cx
            .background_executor()
            .spawn(async move { FileScope::new(source.root, source.worktrees, queue) });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if request != this.files.scope_request {
                    return;
                }
                this.files.scope_loading = false;
                match result {
                    Ok(scope) => {
                        this.files.scope = Some(scope);
                        this.files.sync_ignore_completion(cx);
                        if !this.files.dirs.contains_key(Path::new("")) {
                            this.list_file_dirs([PathBuf::new()], cx);
                        }
                        if let Some((path, hit)) = this.files.open.take() {
                            this.read_file(path, hit, w, cx);
                        }
                    }
                    Err(error) => {
                        this.files.scope = None;
                        this.files.sync_ignore_completion(cx);
                        this.files.open = None;
                        this.files.notice = Some(failed(error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn list_file_dirs(&mut self, paths: impl IntoIterator<Item = PathBuf>, cx: &mut Context<Self>) {
        let Some(scope) = self.files.scope.clone() else {
            return;
        };
        self.files.directory_request = self.files.directory_request.wrapping_add(1);
        let request = self.files.directory_request;
        let paths: Vec<_> = paths
            .into_iter()
            .filter(|path| {
                let std::collections::btree_map::Entry::Vacant(slot) =
                    self.files.loading.entry(path.clone())
                else {
                    return false;
                };
                slot.insert(request);
                true
            })
            .collect();
        if paths.is_empty() {
            return;
        }
        let generation = self.files.generation;
        let cancel = self.files.directory_cancel.clone();
        let task = cx.background_executor().spawn(async move {
            paths
                .into_iter()
                .take_while(|_| !cancel.load(Ordering::Acquire))
                .map(|path| {
                    let entries = scope.listed_entries(&path, Some(&cancel));
                    (path, entries)
                })
                .collect()
        });
        cx.spawn(async move |view, cx| {
            let results = task.await;
            let _ = view.update(cx, |this, cx| {
                if this
                    .files
                    .finish_directory_reads(generation, request, results)
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn reload_file_dirs(&mut self, paths: BTreeSet<PathBuf>, cx: &mut Context<Self>) {
        if !paths.is_empty() && self.files.expanding.is_some() {
            self.files.stop_expansion();
            cx.notify();
        }
        // Refreshes need a read that started after the requested change.
        for path in &paths {
            self.files.loading.remove(path);
        }
        self.list_file_dirs(paths, cx);
    }

    fn set_all_file_dirs(&mut self, collapse: bool, cx: &mut Context<Self>) {
        self.files.stop_expansion();
        if collapse {
            self.files.expanded.clear();
            self.update_expanded_tree(cx);
            return;
        }
        let Some(scope) = self.files.scope.clone() else {
            return;
        };
        let filter = self
            .files
            .changed_only
            .then(|| self.files.git_changes.clone());
        let request = Arc::new(AtomicBool::new(false));
        self.files.expanding = Some(request.clone());
        self.files.notice = None;
        let cancelled = request.clone();
        let task = cx.background_executor().spawn(async move {
            let mut directories = BTreeMap::new();
            let result = scope.list_tree(
                &cancelled,
                |path| {
                    filter
                        .as_ref()
                        .is_none_or(|changes| git_status(changes, path).is_some())
                },
                |path, entries| {
                    directories.insert(path, entries);
                },
            );
            (directories, result)
        });
        cx.spawn(async move |view, cx| {
            let (directories, result) = task.await;
            let _ = view.update(cx, |this, cx| {
                if request.load(Ordering::Acquire) {
                    return;
                }
                this.files.expanding = None;
                for (path, entries) in directories {
                    this.files.loading.remove(&path);
                    if !path.as_os_str().is_empty() {
                        this.files.expanded.insert(path.clone());
                    }
                    this.files.dirs.insert(path, entries);
                }
                if let Err(error) = result {
                    this.files.notice = Some(failed(error));
                }
                this.update_expanded_tree(cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn update_expanded_tree(&mut self, cx: &mut Context<Self>) {
        self.files.rebuild_tree();
        if let Some(scroll) = &self.files.tree_scroll
            && !self.files.rows.is_empty()
        {
            scroll.scroll_to_item(self.files.cursor, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    pub(super) fn sync_files_git_status(&mut self) {
        let Some(source) = &self.files.source else {
            return;
        };
        self.files.git_changes = self
            .members
            .iter()
            .filter(|member| member.present && member.outline.file_count() > 0)
            .filter_map(|member| {
                let path = member.tree.root_path.strip_prefix(&source.root).ok()?;
                Some((path.to_owned(), member.outline.clone()))
            })
            .collect();
        if self.files.changed_only {
            self.files.rebuild_tree();
        }
    }

    pub(super) fn reload_file_dirs_after_git(
        &mut self,
        batch: &RefreshBatch,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = &self.files.source else {
            return;
        };
        if self.dashboard || self.entry != Entry::Files {
            return;
        }
        let affected: Vec<_> = source
            .worktrees
            .iter()
            .filter(|tree| {
                batch.worktrees.contains(*tree) || batch.repositories.contains(&tree.common_git_dir)
            })
            .filter_map(|tree| tree.root_path.strip_prefix(&source.root).ok())
            .collect();
        let mut paths: BTreeSet<_> = self
            .files
            .dirs
            .keys()
            .chain(self.files.loading.keys())
            .filter(|path| {
                affected
                    .iter()
                    .any(|root| path.starts_with(root) || root.starts_with(path))
            })
            .cloned()
            .collect();
        paths.retain(|path| {
            if path.as_os_str().is_empty() || self.files.expanded.contains(path) {
                return true;
            }
            self.files.dirs.remove(path);
            self.files.loading.remove(path);
            false
        });
        self.reload_file_dirs(paths, cx);
    }

    pub(in crate::ui) fn open_file_path(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_files_scope(w, cx);
        self.read_file(path, None, w, cx);
    }

    fn navigate_file(
        &mut self,
        path: PathBuf,
        hit: Option<SearchHit>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if hit.is_none()
            && self
                .files
                .document
                .as_ref()
                .is_some_and(|doc| doc.path == path && doc.generation == self.files.generation)
        {
            cancel(&mut self.files.read);
            self.files.tree_hidden = true;
            self.files.search.hide();
            self.focus_file_document(w, cx);
            cx.notify();
            return;
        }
        let next_path = path.clone();
        let next_hit = hit.clone();
        if !self.guard_files(w, cx, move |this, w, cx| {
            this.read_file(next_path, next_hit, w, cx)
        }) {
            self.read_file(path, hit, w, cx);
        }
    }

    fn read_file(
        &mut self,
        path: PathBuf,
        hit: Option<SearchHit>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_navigation_busy() {
            return;
        }
        let Some(scope) = self
            .files
            .scope
            .clone()
            .filter(|_| !self.files.scope_loading)
        else {
            if self.files.scope_loading {
                self.files.open = Some((path, hit));
            }
            return;
        };
        cancel(&mut self.files.read);
        self.files.clear_inline_blame(cx);
        self.files.notice = None;
        let request = Arc::new(AtomicBool::new(false));
        self.files.read = Some(request.clone());
        let pending = request.clone();
        self.files.refresh_image_neighbors(Some(&path));
        let relative = path.clone();
        let position = hit.as_ref().and_then(|hit| hit.line.zip(hit.column));
        let task = cx.background_executor().spawn(async move {
            if pending.load(Ordering::Acquire) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            if let Some(hit) = hit {
                if !hit.is_current(&scope)? {
                    return Err(io::Error::other("stale search result"));
                }
                if hit.is_read_only() {
                    return Ok(Arc::new(DocumentContent::Large(
                        syntax::preview(&relative, &hit.snippet, &pending),
                        position,
                    )));
                }
            }
            DocumentContent::read(&scope, &relative, &pending)
        });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if request.load(Ordering::Acquire) {
                    return;
                }
                this.files.read = None;
                match result {
                    Ok(content) => {
                        this.files.set_document(
                            Some(Document {
                                path,
                                generation: this.files.generation,
                                content,
                            }),
                            cx,
                        );
                        this.files.ignore.invalidate();
                        this.files.markdown.reset(position.is_some(), cx);
                        this.files.tree_hidden = true;
                        this.files.search.hide();
                        let text = this
                            .files
                            .document
                            .as_ref()
                            .and_then(Document::original)
                            .map(|document| document.text.clone())
                            .unwrap_or_default();
                        this.load_editor_text(text, position, w, cx);
                        if position.is_none()
                            && this
                                .files
                                .document
                                .as_ref()
                                .is_some_and(Document::has_svg_preview)
                        {
                            this.show_svg_preview(cx);
                        }
                        this.focus_file_document(w, cx);
                    }
                    Err(error) => {
                        this.files.refresh_image_neighbors(None);
                        this.files.notice = Some(failed(error));
                        this.refresh_inline_blame(false, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn load_editor_text(
        &mut self,
        text: String,
        position: Option<(usize, usize)>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = position.filter(|_| !text.is_empty()).map(|(line, column)| {
            let utf16 = text
                .split('\n')
                .nth(line.saturating_sub(1))
                .unwrap_or("")
                .chars()
                .take(column.saturating_sub(1))
                .map(char::len_utf16)
                .sum::<usize>();
            Position::new(line.saturating_sub(1) as u32, utf16 as u32)
        });
        let unwrapped = !editor_soft_wrap(&text);
        let changed = std::mem::replace(&mut self.files.editor_unwrapped, unwrapped) != unwrapped;
        let path = self
            .files
            .document
            .as_ref()
            .filter(|doc| doc.original().is_some())
            .map(|doc| doc.path.as_path());
        self.files.editor().update(cx, |editor, cx| {
            crate::ui::preview::set_editor_language(editor, path, cx);
            if changed && unwrapped {
                editor.set_soft_wrap(false, w, cx);
            }
            editor.set_value(text, w, cx);
            if changed && !unwrapped {
                editor.set_soft_wrap(true, w, cx);
            }
            if let Some(cursor) = cursor {
                editor.set_cursor_position(cursor, w, cx);
            }
        });
        self.files.markdown.edited();
        self.refresh_inline_blame(false, cx);
    }

    fn focus_file_document(&self, w: &mut Window, cx: &App) {
        let has_editor = self.files.document.as_ref().is_some_and(|doc| {
            doc.original().is_some()
                && !self.files.showing_svg()
                && !(markdown::markdown_path(&doc.path) && self.files.markdown.preview_only(w))
        });
        let focus = if has_editor {
            self.files.editor().read(cx).focus_handle(cx)
        } else {
            self.files.preview_focus().clone()
        };
        w.on_next_frame(move |w, cx| w.focus(&focus, cx));
    }

    fn focus_file_tree(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.files.image_expanded = false;
        self.files.tree_hidden = false;
        let focus = self.files.tree_focus().clone();
        w.on_next_frame(move |w, cx| w.focus(&focus, cx));
        cx.notify();
    }

    pub(in crate::ui) fn guard_files(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
        after: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> bool {
        if self.files.search.applying() {
            self.files.search.cancel_apply(after);
            return true;
        }
        if self.file_navigation_busy() {
            self.files.notice = Some(message("files_busy"));
            cx.notify();
            return true;
        }
        if !self.files.dirty(cx) {
            return false;
        }
        let after: Rc<RefCell<Option<AfterSave>>> = Rc::new(RefCell::new(Some(Box::new(after))));
        let Some(doc) = self.files.document.as_ref() else {
            return false;
        };
        let label = path_label(&doc.path);
        let can_save = self.files.scope.is_some() && doc.generation == self.files.generation;
        let view = cx.entity().downgrade();
        let cancel_focus = cx.focus_handle().tab_stop(true);
        let discard_focus = cx.focus_handle().tab_stop(true);
        let save_focus = cx.focus_handle().tab_stop(can_save);
        let initial_focus = cancel_focus.clone();
        let width = (w.viewport_size().width - px(32.)).clamp(px(260.), px(500.));
        w.open_alert_dialog(cx, move |alert, _, _| {
            let save = view.clone();
            let discard = view.clone();
            let save_after = after.clone();
            let discard_after = after.clone();
            let discard_draft = move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                let Some(after) = discard_after.borrow_mut().take() else {
                    return;
                };
                w.close_dialog(cx);
                let _ = discard.update(cx, |this, cx| {
                    this.files.set_document(None, cx);
                    this.files.markdown.invalidate(cx);
                    this.files.ignore.invalidate();
                    after(this, w, cx);
                    cx.notify();
                });
            };
            let save_draft = move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                let Some(after) = save_after.borrow_mut().take() else {
                    return;
                };
                w.close_dialog(cx);
                let _ = save.update(cx, |this, cx| this.save_file(Some(after), w, cx));
            };
            let confirm_cancel = cancel_focus.clone();
            let confirm_discard = discard_focus.clone();
            let confirm_save = save_focus.clone();
            let discard_by_key = discard_draft.clone();
            let save_by_key = save_draft.clone();
            alert
                .title(message("files_unsaved"))
                .width(width)
                .description(label.clone())
                .on_ok(move |event, w, cx| {
                    if confirm_cancel.is_focused(w) {
                        return true;
                    }
                    if confirm_discard.is_focused(w) {
                        discard_by_key(event, w, cx);
                    } else if can_save && confirm_save.is_focused(w) {
                        save_by_key(event, w, cx);
                    }
                    false
                })
                .footer(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .justify_end()
                        .child(
                            button("files-guard-cancel", "diff_cancel")
                                .track_focus(&cancel_focus)
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            button("files-guard-discard", "files_discard")
                                .track_focus(&discard_focus)
                                .on_click(discard_draft),
                        )
                        .child(
                            button("files-guard-save", "files_save")
                                .track_focus(&save_focus)
                                .tab_stop(can_save)
                                .disabled(!can_save)
                                .on_click(save_draft),
                        ),
                )
        });
        w.on_next_frame(move |w, cx| {
            if w.has_active_dialog(cx) {
                w.focus(&initial_focus, cx);
            }
        });
        true
    }

    fn save_file(&mut self, after: Option<AfterSave>, w: &mut Window, cx: &mut Context<Self>) {
        if self.file_navigation_busy() || self.files.read.is_some() {
            return;
        }
        let Some((scope, document, original)) = self
            .files
            .scope
            .clone()
            .zip(self.files.document.as_ref())
            .filter(|(_, doc)| doc.generation == self.files.generation)
            .and_then(|(scope, doc)| {
                doc.original()
                    .cloned()
                    .map(|original| (scope, doc.path.clone(), original))
            })
        else {
            self.files.notice = Some(message("files_stale"));
            cx.notify();
            return;
        };
        let text = self.files.editor().read(cx).value().to_string();
        if text == original.text {
            if let Some(after) = after {
                after(self, w, cx);
            }
            return;
        }
        self.files.writing = true;
        let generation = self.files.generation;
        let root = document.clone();
        let task = cx
            .background_executor()
            .spawn(async move { scope.save(&document, &original, &text) });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.files.writing = false;
                if this.files.generation != generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(original) => {
                        if let Some(doc) = this.files.document.as_mut() {
                            doc.content = Arc::new(DocumentContent::Text(original));
                        }
                        this.files.notice = Some(message("files_saved"));
                        this.refresh_files_after_write([root.as_path()], cx);
                        if let Some(after) = after {
                            after(this, w, cx);
                        }
                    }
                    Err(error) => this.files.notice = Some(failed(error)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh_files_after_write<'a>(
        &mut self,
        paths: impl IntoIterator<Item = &'a Path>,
        cx: &mut Context<Self>,
    ) {
        self.files.search.invalidate_results();
        let mut directories = BTreeSet::new();
        for path in paths {
            let Some(parent) = path.parent() else {
                continue;
            };
            directories.insert(parent.to_owned());
            if matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some(".gitignore" | ".ignore")
            ) {
                directories.extend(
                    self.files
                        .dirs
                        .keys()
                        .chain(self.files.loading.keys())
                        .filter(|path| path.starts_with(parent))
                        .cloned(),
                );
            }
        }
        self.reload_file_dirs(directories, cx);
    }

    fn activate_file_entry(
        &mut self,
        entry: DirectoryEntry,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match entry.kind {
            EntryKind::Directory => {
                self.files.stop_expansion();
                if !self.files.expanded.remove(&entry.path) {
                    self.files.expanded.insert(entry.path.clone());
                    if !self.files.dirs.contains_key(&entry.path) {
                        self.list_file_dirs([entry.path], cx);
                    }
                }
                self.files.rebuild_tree();
                cx.notify();
            }
            EntryKind::File => self.navigate_file(entry.path, None, w, cx),
            EntryKind::Link | EntryKind::Other => {
                self.files.notice = Some(message("files_unsupported"));
                cx.notify();
            }
        }
    }

    fn file_tree_key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let Some((depth, row)) = self.files.rows.get(self.files.cursor).cloned() else {
            return;
        };
        let entry = row.entry;
        match event.keystroke.key.as_str() {
            "up" => self.files.cursor = self.files.cursor.saturating_sub(1),
            "down" => self.files.cursor = (self.files.cursor + 1).min(self.files.rows.len() - 1),
            "left" if self.files.expanded.contains(&entry.path) => {
                self.activate_file_entry(entry, w, cx)
            }
            "left" => {
                if let Some(parent) = entry.path.parent()
                    && let Some(index) = self
                        .files
                        .rows
                        .iter()
                        .position(|(_, r)| r.entry.path == parent)
                {
                    self.files.cursor = index;
                }
            }
            "right"
                if entry.kind == EntryKind::Directory
                    && !self.files.expanded.contains(&entry.path) =>
            {
                self.activate_file_entry(entry, w, cx)
            }
            "right" if entry.kind == EntryKind::Directory => {
                if self
                    .files
                    .rows
                    .get(self.files.cursor + 1)
                    .is_some_and(|(next, _)| *next > depth)
                {
                    self.files.cursor += 1;
                }
            }
            "enter" => self.activate_file_entry(entry, w, cx),
            _ if context_menu::is_trigger(event) => {
                let menu = self.file_entry_menu(entry, cx);
                let anchor = self
                    .files
                    .tree_scroll
                    .as_ref()
                    .and_then(|scroll| context_menu::list_anchor(scroll, self.files.cursor));
                context_menu::show(w, cx, anchor, menu);
                cx.stop_propagation();
                return;
            }
            _ => return,
        }
        if let Some(scroll) = &self.files.tree_scroll {
            scroll.scroll_to_item(self.files.cursor, ScrollStrategy::Nearest);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn file_tree(&self, w: &Window, cx: &Context<Self>) -> impl IntoElement {
        let tree_focused = self.files.tree_focus().is_focused(w);
        let keyboard_active = tree_focused && w.last_input_was_keyboard();
        let palette = theme::active_palette(cx);
        let scroll = self
            .files
            .tree_scroll
            .as_ref()
            .expect("tree scroll initialized");
        div()
            .id("files-directory-tree")
            .role(Role::Tree)
            .aria_label(message("files_tree"))
            .track_focus(self.files.tree_focus())
            .on_key_down(cx.listener(Self::file_tree_key))
            .min_h_0()
            .flex_1()
            .relative()
            .when(
                self.files.changed_only
                    && self.files.rows.is_empty()
                    && self.files.dirs.contains_key(Path::new("")),
                |tree| {
                    tree.child(
                        Label::new(message("files_no_git_changes"))
                            .px_2()
                            .py_1()
                            .text_color(cx.theme().muted_foreground),
                    )
                },
            )
            .child(
                uniform_list(
                    "files-directory-list",
                    self.files.rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let document = this
                            .files
                            .document
                            .as_ref()
                            .filter(|doc| doc.generation == this.files.generation);
                        range
                            .filter_map(|index| {
                                this.files.rows.get(index).map(|(depth, row)| {
                                    let entry = &row.entry;
                                    let name = entry
                                        .path
                                        .file_name()
                                        .unwrap_or(entry.path.as_os_str())
                                        .to_string_lossy()
                                        .into_owned();
                                    let open = this.files.expanded.contains(&entry.path);
                                    let selected =
                                        document.is_some_and(|doc| doc.path == entry.path);
                                    let directory = entry.kind == EntryKind::Directory;
                                    let git_status =
                                        git_status(&this.files.git_changes, &entry.path);
                                    let colors = git_status
                                        .map(|status| status.colors(cx.theme().is_dark(), palette));
                                    let foreground = colors.map_or_else(
                                        || {
                                            theme::file_tree_foreground(
                                                cx.theme(),
                                                row.hidden,
                                                row.ignored,
                                            )
                                        },
                                        |(_, foreground)| foreground,
                                    );
                                    let mut details = Vec::new();
                                    if let Some(status) = git_status {
                                        details.push(message(status.label().1));
                                    }
                                    if row.hidden {
                                        details.push(message("files_hidden"));
                                    }
                                    if row.ignored {
                                        details.push(message("files_matches_ignore"));
                                    }
                                    let details =
                                        (!details.is_empty()).then(|| details.join(" · "));
                                    let path = path_label(&entry.path);
                                    let active_row = tree_focused && this.files.cursor == index;
                                    let current = selected || active_row;
                                    let marked = selected || (active_row && document.is_none());
                                    let focused = keyboard_active && active_row;
                                    let theme = cx.theme();
                                    let [fill, hover, pressed] = theme::file_tree_row_colors(
                                        colors.map_or(theme.sidebar, |(bg, _)| bg),
                                        theme.foreground,
                                        current,
                                        row.ignored && colors.is_none(),
                                    );
                                    let icon = match entry.kind {
                                        EntryKind::Directory if open => {
                                            assets::IconName::FolderOpen
                                        }
                                        EntryKind::Directory => assets::IconName::Folder,
                                        EntryKind::Link => assets::IconName::ArrowUpRight,
                                        _ => assets::IconName::FileText,
                                    };
                                    let click = entry.clone();
                                    let menu = this.file_entry_menu(entry.clone(), cx);
                                    context_menu::attach(
                                        h_flex()
                                            .id(("files-tree-row", index))
                                            .role(Role::TreeItem)
                                            .aria_level(*depth + 1)
                                            .aria_label(path)
                                            .aria_selected(selected)
                                            .when(active_row, |row| row.aria_active_descendant())
                                            .when(directory, |row| row.aria_expanded(open))
                                            .w_full()
                                            .h(FILE_TREE_ROW_HEIGHT)
                                            .min_w_0()
                                            .relative()
                                            .gap_2()
                                            .pl(px(5. + (*depth).min(14) as f32 * 13.))
                                            .pr(px(7.))
                                            .cursor_pointer()
                                            .bg(fill)
                                            .hover(|row| row.bg(hover))
                                            .active(|row| row.bg(pressed))
                                            .border_1()
                                            .border_color(if focused {
                                                theme.ring
                                            } else {
                                                transparent_black()
                                            })
                                            .when(marked, |row| {
                                                row.child(
                                                    div()
                                                        .absolute()
                                                        .left(px(2.))
                                                        .top_1()
                                                        .bottom_1()
                                                        .w(px(2.))
                                                        .rounded_full()
                                                        .bg(theme.primary),
                                                )
                                            })
                                            .child(div().w(px(12.)).flex_none().when(
                                                directory,
                                                |slot| {
                                                    slot.child(
                                                        Icon::new(if open {
                                                            assets::IconName::ChevronDown
                                                        } else {
                                                            assets::IconName::ChevronRight
                                                        })
                                                        .size(px(12.))
                                                        .text_color(foreground),
                                                    )
                                                },
                                            ))
                                            .child(
                                                Icon::new(icon)
                                                    .size(px(15.))
                                                    .text_color(foreground)
                                                    .flex_none(),
                                            )
                                            .child(
                                                Label::new(name)
                                                    .text_color(foreground)
                                                    .min_w_0()
                                                    .truncate(),
                                            )
                                            .when_some(git_status, |row, status| {
                                                let symbol = status.label().0;
                                                row.when(!symbol.is_empty(), |row| {
                                                    row.child(
                                                        Label::new(symbol)
                                                            .ml_auto()
                                                            .flex_none()
                                                            .text_xs()
                                                            .text_color(foreground),
                                                    )
                                                })
                                            })
                                            .when_some(details, |row, details| {
                                                let details: SharedString = details.into();
                                                row.aria_description(details.clone()).tooltip(
                                                    move |w, cx| {
                                                        Tooltip::new(details.clone()).build(w, cx)
                                                    },
                                                )
                                            })
                                            .on_click(cx.listener(move |this, _, w, cx| {
                                                this.files.cursor = index;
                                                w.focus(this.files.tree_focus(), cx);
                                                this.activate_file_entry(click.clone(), w, cx);
                                            })),
                                        menu,
                                    )
                                    .into_any_element()
                                })
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(scroll)
                .size_full(),
            )
            .vertical_scrollbar(scroll)
    }

    pub(super) fn files_panel(&mut self, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_files_scope(w, cx);
        self.ensure_markdown(cx);
        let narrow = w.viewport_size().width < px(880.);
        let searching = self.files_search_visible(w);
        let expanded = !searching
            && self.files.image_expanded
            && (self.files.showing_svg()
                || self
                    .files
                    .document
                    .as_ref()
                    .is_some_and(|doc| matches!(&*doc.content, DocumentContent::Image(..))));
        let navigation = if narrow {
            !self.files.tree_hidden
        } else {
            !expanded
        };
        let editor = !narrow || !navigation;
        if expanded && !navigation {
            return self.file_document_panel(w, cx);
        }
        let busy = self.file_navigation_busy();
        let can_expand = !self.files.scope_loading
            && self.files.scope.is_some()
            && self.files.expanding.is_none()
            && self
                .files
                .rows
                .iter()
                .any(|(_, row)| row.entry.kind == EntryKind::Directory);
        let can_collapse = self.files.expanding.is_some() || !self.files.expanded.is_empty();
        div()
            .id("files-page")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .min_w_0()
            .bg(cx.theme().background)
            .child(
                Toolbar::new("files-toolbar")
                    .aria_label(message("files_page"))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .when(narrow, |d| {
                        d.child(
                            Button::new("files-toggle-tree")
                                .ghost()
                                .icon(assets::IconName::PanelLeft)
                                .label(message("files_tree"))
                                .selected(navigation)
                                .toggled(navigation)
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.files.tree_hidden = !this.files.tree_hidden;
                                    if !this.files.tree_hidden {
                                        w.focus(this.files.tree_focus(), cx);
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new("files-find-name")
                            .ghost()
                            .icon(assets::IconName::FileSearch)
                            .label(message("files_quick_open"))
                            .on_click(
                                cx.listener(|this, _, w, cx| this.start_file_search(false, w, cx)),
                            ),
                    )
                    .child(
                        Button::new("files-find-content")
                            .ghost()
                            .icon(assets::IconName::Search)
                            .label(message("files_find_content"))
                            .on_click(
                                cx.listener(|this, _, w, cx| this.start_file_search(true, w, cx)),
                            ),
                    )
                    .child(
                        Button::new("files-changed-only")
                            .ghost()
                            .icon(assets::IconName::ListFilter)
                            .label(message("files_changed_only"))
                            .selected(self.files.changed_only)
                            .toggled(self.files.changed_only)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.files.stop_expansion();
                                this.files.changed_only = !this.files.changed_only;
                                this.update_expanded_tree(cx);
                            })),
                    )
                    .child(
                        h_flex()
                            .ml_auto()
                            .gap_2()
                            .child(
                                file_icon_button(
                                    "files-new-root",
                                    "files_new_file",
                                    assets::IconName::FilePlus,
                                )
                                .disabled(busy || self.files.scope.is_none())
                                .on_click(cx.listener(
                                    |this, _, w, cx| {
                                        this.file_prompt(
                                            FileAction::Create(PathBuf::new(), false),
                                            w,
                                            cx,
                                        )
                                    },
                                )),
                            )
                            .child(
                                file_icon_button(
                                    "files-new-dir-root",
                                    "files_new_folder",
                                    assets::IconName::FolderPlus,
                                )
                                .disabled(busy || self.files.scope.is_none())
                                .on_click(cx.listener(
                                    |this, _, w, cx| {
                                        this.file_prompt(
                                            FileAction::Create(PathBuf::new(), true),
                                            w,
                                            cx,
                                        )
                                    },
                                )),
                            )
                            .child(
                                file_icon_button(
                                    "files-refresh",
                                    "refresh",
                                    assets::IconName::RefreshCw,
                                )
                                .disabled(busy)
                                .on_click(cx.listener(
                                    |this, _, w, cx| {
                                        if let Some(source) = &this.files.source {
                                            let root = source.root.clone();
                                            for i in 0..this.members.len() {
                                                let member = &this.members[i];
                                                if member.present
                                                    && member.tree.root_path.starts_with(&root)
                                                {
                                                    this.refresh_member(i, cx);
                                                }
                                            }
                                        }
                                        this.refresh_files(w, cx);
                                    },
                                )),
                            )
                            .when(navigation, |actions| {
                                actions.children(
                                    [
                                        (
                                            "files-expand-all",
                                            "tree_expand_all",
                                            assets::IconName::ListChevronsUpDown,
                                            false,
                                            can_expand,
                                        ),
                                        (
                                            "files-collapse-all",
                                            "tree_collapse_all",
                                            assets::IconName::ListChevronsDownUp,
                                            true,
                                            can_collapse,
                                        ),
                                    ]
                                    .map(
                                        |(id, label, icon, collapse, enabled)| {
                                            file_icon_button(id, label, icon)
                                                .small()
                                                .disabled(!enabled)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.set_all_file_dirs(collapse, cx);
                                                }))
                                        },
                                    ),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .min_h_0()
                    .flex_1()
                    .when(navigation, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .min_h_0()
                                .min_w_0()
                                .bg(cx.theme().sidebar)
                                .when(narrow, |d| d.flex_1())
                                .when(!narrow, |d| {
                                    d.w(px(252.))
                                        .flex_none()
                                        .border_r_1()
                                        .border_color(cx.theme().border)
                                })
                                .child(self.file_tree(w, cx)),
                        )
                    })
                    .when(editor, |d| {
                        d.child(div().flex().flex_col().flex_1().min_w_0().min_h_0().child(
                            if searching {
                                self.file_search_panel(cx)
                            } else {
                                self.file_document_panel(w, cx)
                            },
                        ))
                    }),
            )
            .into_any_element()
    }

    fn files_search_visible(&self, w: &Window) -> bool {
        self.files.search.open && (w.viewport_size().width >= px(880.) || self.files.tree_hidden)
    }

    pub(super) fn files_feedback(&self, w: &Window, cx: &Context<Self>) -> Option<StatusBar> {
        let searching = self.files_search_visible(w);
        let (search_busy, search_notice) = if searching {
            self.files.search.feedback()
        } else {
            (false, None)
        };
        let progress = if self.files.expanding.is_some() {
            Some(message("files_expanding_tree"))
        } else {
            (self.files.scope_loading
                || self.files.read.is_some()
                || self.file_navigation_busy()
                || search_busy)
                .then(|| message("files_busy"))
        };
        let file_notice = self
            .files
            .notice
            .clone()
            .filter(|notice| !searching || *notice != message("files_saved"));
        let retry = self.files.retry.is_some();
        let notice = if retry {
            file_notice.or(search_notice)
        } else {
            search_notice.or(file_notice)
        }
        .map(|text| (Role::Status, text));
        (progress.is_some() || notice.is_some() || retry).then(|| {
            panel_feedback(progress, notice)
                .border_t_1()
                .border_color(cx.theme().border)
                .when(retry, |row| {
                    row.right(button("files-retry", "diff_retry").on_click(cx.listener(
                        |this, _, w, cx| {
                            if let Some((action, entry, value)) = this.files.retry.take() {
                                this.prompt_file_action(action, entry, Some(value), w, cx);
                            }
                        },
                    )))
                })
        })
    }

    pub(in crate::ui) fn refresh_sparse_files(
        &mut self,
        tree: &crate::git::repository::Worktree,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.entry == Entry::Files
            && self
                .files
                .source
                .as_ref()
                .is_some_and(|source| source.worktrees.contains(tree))
        {
            self.refresh_files(w, cx);
        }
    }

    pub(in crate::ui) fn refresh_files(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.file_navigation_busy() {
            return;
        }
        self.ensure_files_scope(w, cx);
        if self.files.scope_loading {
            return;
        }
        if self.files.scope.is_none() {
            self.files.source = None;
            self.ensure_files_scope(w, cx);
        } else {
            self.files.notice = None;
            self.files.search.invalidate_results();
            self.files.markdown.refresh_images(cx);
            let mut paths = self.files.expanded.clone();
            paths.insert(PathBuf::new());
            self.files.dirs.retain(|path, _| paths.contains(path));
            self.files.loading.retain(|path, _| paths.contains(path));
            self.reload_file_dirs(paths, cx);
            self.recheck_open_file(w, cx);
            self.refresh_inline_blame(false, cx);
        }
        cx.notify();
    }

    fn recheck_open_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.file_navigation_busy() || self.files.read.is_some() {
            return;
        }
        let Some((scope, doc)) = self
            .files
            .scope
            .clone()
            .zip(self.files.document.as_ref())
            .filter(|(_, doc)| doc.generation == self.files.generation)
        else {
            return;
        };
        let original = doc.content.clone();
        let path = doc.path.clone();
        let relative = path.clone();
        let generation = self.files.generation;
        let request = Arc::new(AtomicBool::new(false));
        self.files.read = Some(request.clone());
        let pending = request.clone();
        let task = cx
            .background_executor()
            .spawn(async move { DocumentContent::read(&scope, &relative, &pending) });
        cx.spawn_in(w, async move |view, cx| {
            let updated = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if request.load(Ordering::Acquire) {
                    return;
                }
                this.files.read = None;
                let still_open = this.files.document.as_ref().is_some_and(|doc| {
                    doc.path == path
                        && doc.generation == generation
                        && Arc::ptr_eq(&doc.content, &original)
                });
                if !still_open || generation != this.files.generation || this.file_navigation_busy()
                {
                    cx.notify();
                    return;
                }
                if let Ok(current) = &updated
                    && current.same_snapshot(&original)
                {
                    cx.notify();
                    return;
                }
                let dirty = this.files.dirty(cx);
                match updated {
                    Ok(content) if !dirty => {
                        let preview_svg = this.files.showing_svg();
                        let text = content
                            .original()
                            .map(|doc| doc.text.clone())
                            .unwrap_or_default();
                        if original.original().is_none() || content.original().is_none() {
                            this.files.markdown.reset(false, cx);
                            this.files.ignore.invalidate();
                        }
                        this.files.set_document(
                            Some(Document {
                                path,
                                generation,
                                content,
                            }),
                            cx,
                        );
                        this.load_editor_text(text, None, w, cx);
                        if preview_svg
                            && this
                                .files
                                .document
                                .as_ref()
                                .is_some_and(Document::has_svg_preview)
                        {
                            this.show_svg_preview(cx);
                        }
                    }
                    _ => this.files.notice = Some(message("files_stale")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn file_document_panel(&self, w: &mut Window, cx: &Context<Self>) -> AnyElement {
        let Some(doc) = &self.files.document else {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(assets::IconName::FileText).size(px(26.)))
                .child(Label::new(message("files_select")))
                .into_any_element();
        };
        let name = doc
            .path
            .file_name()
            .unwrap_or(doc.path.as_os_str())
            .to_string_lossy();
        let readonly = self.file_navigation_busy() || self.files.read.is_some();
        let detached = doc.generation != self.files.generation || self.files.scope.is_none();
        let root = self
            .files
            .source
            .as_ref()
            .filter(|_| !detached)
            .map(|source| dunce::simplified(&source.root));
        let path = path_label(&root.map_or_else(|| doc.path.clone(), |root| root.join(&doc.path)));
        let parent = doc
            .path
            .parent()
            .map(|parent| {
                root.and_then(Path::file_name)
                    .map_or_else(|| parent.to_owned(), |name| Path::new(name).join(parent))
            })
            .filter(|parent| !parent.as_os_str().is_empty());
        let dirty = self.files.dirty(cx);
        let mut toolbar = Toolbar::new("files-editor-toolbar")
            .aria_label(message("files_editor"))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .id("files-document-path")
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        Icon::new(assets::IconName::FileText)
                            .size(px(17.))
                            .flex_none(),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(
                                Label::new(name.into_owned())
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate(),
                            )
                            .when_some(parent, |column, dir| {
                                column.child(
                                    Label::new(path_label(&dir))
                                        .text_size(px(12.))
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate(),
                                )
                            }),
                    )
                    .tooltip(move |w, cx| Tooltip::new(path.clone()).build(w, cx)),
            )
            .when(dirty, |d| {
                d.child(
                    Label::new(message("files_modified")).text_color(cx.theme().muted_foreground),
                )
            });
        let showing_svg = self.files.showing_svg();
        toolbar = toolbar.when(doc.has_svg_preview(), |toolbar| {
            toolbar.child(
                Button::new("files-toggle-svg")
                    .ghost()
                    .label(message(if showing_svg {
                        "preview_view_source"
                    } else {
                        "preview_view_image"
                    }))
                    .disabled(readonly)
                    .on_click(cx.listener(|this, _, w, cx| {
                        if this.files.showing_svg() {
                            this.files.set_svg_view(SvgView::Source, cx);
                        } else {
                            this.show_svg_preview(cx);
                        }
                        this.focus_file_document(w, cx);
                        cx.notify();
                    })),
            )
        });
        if doc.original().is_none() {
            return self.file_preview_panel(doc, toolbar, detached, cx);
        }
        let markdown = markdown::markdown_path(&doc.path);
        toolbar = toolbar.child(
            Button::new("files-save")
                .when(dirty, |button| button.primary())
                .when(!dirty, |button| button.ghost())
                .icon(assets::IconName::Save)
                .label(message("files_save"))
                .disabled(detached || readonly || !dirty)
                .on_click(cx.listener(|this, _, w, cx| this.save_file(None, w, cx))),
        );
        let (toolbar, body) = if showing_svg {
            self.svg_viewport(toolbar, cx)
        } else {
            self.file_source_panel(doc, toolbar, readonly, w, cx)
        };
        div()
            .id("files-document")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, w, cx| {
                let mods = event.keystroke.modifiers;
                let preview_only = markdown && this.files.markdown.preview_only(w);
                let search_shortcut =
                    preview_only && mods.secondary(cx) && mods.number_of_modifiers() == 1;
                match event.keystroke.key.as_str() {
                    "f6" => this.focus_file_tree(w, cx),
                    "s" if mods.platform || mods.control => this.save_file(None, w, cx),
                    "f" if search_shortcut => this.search_in_file(false, w, cx),
                    "h" if search_shortcut && !cfg!(target_os = "macos") => {
                        this.search_in_file(true, w, cx)
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(toolbar)
            .child(body)
            .when(ignore::is_ignore_file(&doc.path), |d| {
                d.child(self.ignore_panel(w, cx))
            })
            .into_any_element()
    }

    fn file_source_panel(
        &self,
        doc: &Document,
        toolbar: Toolbar,
        readonly: bool,
        w: &mut Window,
        cx: &Context<Self>,
    ) -> (Toolbar, AnyElement) {
        let toolbar = toolbar
            .child(
                file_icon_button(
                    "files-find-editor",
                    "files_in_file",
                    assets::IconName::Search,
                )
                .on_click(cx.listener(|this, _, w, cx| this.search_in_file(false, w, cx))),
            )
            .child(
                file_icon_button(
                    "files-replace-editor",
                    "files_replace",
                    assets::IconName::Replace,
                )
                .on_click(cx.listener(|this, _, w, cx| this.search_in_file(true, w, cx))),
            );
        let editor = context_menu::attach(
            div()
                .id("files-editor-container")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .border_l(px(2.))
                .border_color(
                    if self.files.editor().read(cx).focus_handle(cx).is_focused(w) {
                        cx.theme().ring
                    } else {
                        cx.theme().background
                    },
                )
                .capture_action(cx.listener(|this, _: &IndentInline, w, cx| {
                    this.move_editor_search_focus(false, w, cx);
                }))
                .capture_action(cx.listener(|this, _: &OutdentInline, w, cx| {
                    this.move_editor_search_focus(true, w, cx);
                }))
                .child(
                    Editor::new(self.files.editor())
                        .h(relative(1.))
                        .appearance(false)
                        .readonly(readonly)
                        .aria_label(message("files_editor")),
                ),
            self.editor_menu(readonly, cx),
        );
        (
            toolbar,
            self.markdown_document(doc, editor.into_any_element(), w, cx),
        )
    }

    fn file_preview_panel(
        &self,
        doc: &Document,
        toolbar: Toolbar,
        detached: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let path = doc.path.clone();
        let showing_svg = self.files.showing_svg();
        let image = showing_svg || matches!(doc.content.as_ref(), DocumentContent::Image(..));
        let mut toolbar = toolbar.child(
            Button::new("files-open-system")
                .ghost()
                .label(message("files_open_system"))
                .when(!image, |button| {
                    button.track_focus(self.files.preview_focus())
                })
                .disabled(detached)
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.system_file_action(path.clone(), true, w, cx)
                })),
        );
        let body = if showing_svg {
            let (tools, preview) = self.svg_viewport(toolbar, cx);
            toolbar = tools;
            preview
        } else {
            match doc.content.as_ref() {
                DocumentContent::Image(image, size) => self.image_viewport(image, *size, cx),
                DocumentContent::Large(excerpt, location) => {
                    let wrap = crate::ui::preview::wrapping(cx);
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .p_4()
                        .gap_2()
                        .child(Label::new(match location {
                            Some((line, column)) => {
                                format!("{} · {line}:{column}", message("files_large_match")).into()
                            }
                            None if excerpt.is_some() => message("files_large_excerpt"),
                            None => message("files_large_preview"),
                        }))
                        .when_some(excerpt.as_ref(), |pane, lines| {
                            let dark = cx.theme().is_dark();
                            pane.child(
                                div()
                                    .id("files-text-excerpt")
                                    .min_h_0()
                                    .flex_1()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .children(lines.iter().map(|line| {
                                        let text = if line.text.is_empty() {
                                            " ".into()
                                        } else {
                                            line.text.clone()
                                        };
                                        div().when(!wrap, |row| row.whitespace_nowrap()).child(
                                            StyledText::new(text)
                                                .with_highlights(line.highlights(dark)),
                                        )
                                    }))
                                    .overflow_scrollbar(),
                            )
                        })
                        .into_any_element()
                }
                DocumentContent::External(key) => div()
                    .p_4()
                    .child(Label::new(message(key)))
                    .into_any_element(),
                DocumentContent::Text(_) => unreachable!("text is rendered in the editor"),
            }
        };
        v_flex()
            .id("files-preview-document")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
                if event.keystroke.key == "f6" {
                    this.focus_file_tree(w, cx);
                    cx.stop_propagation();
                }
            }))
            .child(toolbar)
            .child(body)
            .into_any_element()
    }

    fn move_editor_search_focus(&self, backward: bool, w: &mut Window, cx: &mut App) {
        let editor = self.files.editor().read(cx);
        if !editor.search_session().open || editor.focus_handle(cx).is_focused(w) {
            return;
        }
        if backward {
            w.focus_prev(cx);
        } else {
            w.focus_next(cx);
        }
        cx.stop_propagation();
    }

    fn search_in_file(&mut self, replace: bool, w: &Window, cx: &mut Context<Self>) {
        self.files.markdown.show_editor(w);
        let replace = replace && !self.file_navigation_busy() && self.files.read.is_none();
        self.files
            .editor()
            .update(cx, |editor, cx| editor.open_search(replace, cx));
        cx.notify();
    }

    fn editor_menu(
        &self,
        readonly: bool,
        cx: &Context<Self>,
    ) -> impl Fn(
        gpui_kit::component::menu::PopupMenu,
        &mut Window,
        &mut Context<gpui_kit::component::menu::PopupMenu>,
    ) -> gpui_kit::component::menu::PopupMenu
    + 'static
    + use<> {
        let view = cx.entity().downgrade();
        let markdown = self
            .files
            .document
            .as_ref()
            .is_some_and(|doc| markdown::markdown_path(&doc.path));
        move |mut menu, _, _| {
            for (key, allowed, action) in [
                ("files_undo", !readonly, Box::new(Undo) as Box<dyn Action>),
                ("files_cut", !readonly, Box::new(Cut)),
                ("files_copy", true, Box::new(Copy)),
                ("files_paste", !readonly, Box::new(Paste)),
                ("files_in_file", true, Box::new(Search)),
            ] {
                let view = view.clone();
                menu = menu.item(context_menu::action_item(message(key), allowed).on_click(
                    move |_, w, cx| {
                        let _ = view.update(cx, |view, cx| {
                            let focus = view.files.editor().read(cx).focus_handle(cx);
                            w.focus(&focus, cx);
                            focus.dispatch_action(action.as_ref(), w, cx);
                        });
                    },
                ));
            }
            if markdown {
                menu = Self::markdown_edit_menu(menu, readonly, &view);
            }
            menu
        }
    }
}

#[derive(Clone)]
enum ExpectedFile {
    Entry(DirectoryEntry),
    Saved(TextDocument),
}

impl ExpectedFile {
    fn matches(&self, scope: &FileScope, path: &Path) -> io::Result<bool> {
        match self {
            Self::Entry(entry) => entry.is_current(scope),
            Self::Saved(saved) => Ok(scope
                .text(path)?
                .is_some_and(|current| current.same_snapshot(saved))),
        }
    }
}

#[derive(Clone)]
enum FileAction {
    Create(PathBuf, bool),
    Rename(PathBuf),
    Copy(PathBuf),
    Move(PathBuf),
    Trash(PathBuf),
}

impl FileAction {
    fn label(&self) -> &'static str {
        match self {
            Self::Create(_, true) => "files_new_folder",
            Self::Create(_, false) => "files_new_file",
            Self::Rename(_) => "files_rename",
            Self::Copy(_) => "files_duplicate",
            Self::Move(_) => "files_move",
            Self::Trash(_) => "files_trash",
        }
    }

    fn path(&self) -> &Path {
        match self {
            Self::Create(path, _)
            | Self::Rename(path)
            | Self::Copy(path)
            | Self::Move(path)
            | Self::Trash(path) => path,
        }
    }

    fn is_name(&self) -> bool {
        matches!(self, Self::Create(..) | Self::Rename(_))
    }

    fn execute(&self, scope: &FileScope, target: &Path) -> io::Result<()> {
        match self {
            Self::Create(_, directory) => scope.create(target, *directory),
            Self::Rename(source) | Self::Move(source) => scope.rename(source, target),
            Self::Copy(source) => scope.copy(source, target),
            Self::Trash(source) => scope.trash(source),
        }
    }
}

impl FolderView {
    fn file_entry_menu(
        &self,
        entry: DirectoryEntry,
        cx: &Context<Self>,
    ) -> impl Fn(
        gpui_kit::component::menu::PopupMenu,
        &mut Window,
        &mut Context<gpui_kit::component::menu::PopupMenu>,
    ) -> gpui_kit::component::menu::PopupMenu
    + 'static
    + use<> {
        let view = cx.entity().downgrade();
        let generation = self.files.generation;
        let ordinary = matches!(entry.kind, EntryKind::Directory | EntryKind::File);
        let editable = ordinary && !self.file_navigation_busy();
        move |mut menu, _, _| {
            let open = entry.clone();
            let locate = entry.clone();
            let copy = entry.clone();
            menu = menu
                .item(context_menu::target_item(
                    message("files_open"),
                    ordinary,
                    view.clone(),
                    move |this, w, cx| {
                        this.with_file_entry(
                            generation,
                            open.clone(),
                            w,
                            cx,
                            |this, entry, w, cx| this.activate_file_entry(entry, w, cx),
                        )
                    },
                ))
                .item(context_menu::target_item(
                    message("files_copy_path"),
                    true,
                    view.clone(),
                    move |this, w, cx| {
                        this.with_file_entry(
                            generation,
                            copy.clone(),
                            w,
                            cx,
                            |this, entry, _, cx| {
                                let Some(scope) = &this.files.scope else {
                                    return;
                                };
                                let path = scope.root().join(entry.path);
                                if let Some(text) = path.to_str() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        text.to_owned(),
                                    ));
                                } else {
                                    this.files.notice = Some(message("files_clipboard_failed"));
                                    cx.notify();
                                }
                            },
                        )
                    },
                ))
                .item(context_menu::target_item(
                    message("files_reveal"),
                    ordinary,
                    view.clone(),
                    move |this, w, cx| {
                        this.with_file_entry(
                            generation,
                            locate.clone(),
                            w,
                            cx,
                            |this, entry, w, cx| this.system_file_action(entry.path, false, w, cx),
                        )
                    },
                ));
            let path = entry.path.clone();
            let mut actions = Vec::new();
            if entry.kind == EntryKind::Directory {
                actions.push(FileAction::Create(path.clone(), false));
                actions.push(FileAction::Create(path.clone(), true));
            }
            actions.extend([
                FileAction::Rename(path.clone()),
                FileAction::Copy(path.clone()),
                FileAction::Move(path.clone()),
                FileAction::Trash(path),
            ]);
            for action in actions {
                let entry = entry.clone();
                menu = menu.item(context_menu::target_item(
                    message(action.label()),
                    editable,
                    view.clone(),
                    move |this, w, cx| {
                        let action = action.clone();
                        this.with_file_entry(
                            generation,
                            entry.clone(),
                            w,
                            cx,
                            move |this, entry, w, cx| {
                                this.prompt_file_action(
                                    action,
                                    Some(ExpectedFile::Entry(entry)),
                                    None,
                                    w,
                                    cx,
                                );
                            },
                        )
                    },
                ));
            }
            menu
        }
    }

    fn with_file_entry(
        &mut self,
        generation: u64,
        entry: DirectoryEntry,
        w: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, DirectoryEntry, &mut Window, &mut Context<Self>) + 'static,
    ) -> bool {
        let Some(scope) = self
            .files
            .scope
            .clone()
            .filter(|_| self.files.generation == generation)
        else {
            return false;
        };
        let candidate = entry.clone();
        let task = cx
            .background_executor()
            .spawn(async move { candidate.is_current(&scope) });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if this.files.generation != generation {
                    return;
                }
                match result {
                    Ok(true) => then(this, entry, w, cx),
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        this.files.notice = Some(failed(error));
                    }
                    _ => {
                        let path = path_label(&entry.path);
                        let notice = message("files_stale");
                        this.files.notice = Some(format!("{path}\n{notice}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    fn system_file_action(
        &mut self,
        path: PathBuf,
        open: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scope) = self.files.scope.clone() else {
            return;
        };
        let generation = self.files.generation;
        let task = cx
            .background_executor()
            .spawn(async move { scope.resolve(&path) });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                if this.files.generation != generation {
                    return;
                }
                match result {
                    Ok(path) if open => cx.open_with_system(&path),
                    Ok(path) => cx.reveal_path(&path),
                    Err(error) => {
                        this.files.notice = Some(failed(error));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn file_prompt(&mut self, action: FileAction, w: &mut Window, cx: &mut Context<Self>) {
        self.prompt_file_action(action, None, None, w, cx);
    }

    fn prompt_file_action(
        &mut self,
        action: FileAction,
        entry: Option<ExpectedFile>,
        value: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_navigation_busy() || self.files.scope.is_none() {
            return;
        }
        let affected = matches!(
            action,
            FileAction::Rename(_) | FileAction::Move(_) | FileAction::Trash(_)
        ) && self
            .files
            .document
            .as_ref()
            .is_some_and(|doc| doc.path.starts_with(action.path()));
        if affected && self.files.dirty(cx) {
            self.guard_files(w, cx, move |this, w, cx| {
                let entry = this
                    .files
                    .document
                    .as_ref()
                    .filter(|doc| {
                        doc.path == action.path() && doc.generation == this.files.generation
                    })
                    .and_then(|doc| doc.original().cloned())
                    .map(ExpectedFile::Saved)
                    .or(entry);
                this.prompt_file_action(action, entry, value, w, cx)
            });
            return;
        }
        let generation = self.files.generation;
        let confirm_trash = matches!(action, FileAction::Trash(_));
        let field = (!confirm_trash).then(|| {
            let state = cx.new(|cx| {
                InputState::new(w, cx).placeholder(message(if action.is_name() {
                    "files_name"
                } else {
                    "files_destination"
                }))
            });
            if let Some(value) = value {
                state.update(cx, |state, cx| state.set_value(value, w, cx));
            } else if matches!(action, FileAction::Rename(_)) {
                let name = action
                    .path()
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                state.update(cx, |state, cx| state.set_value(name, w, cx));
            }
            state
        });
        let cancel_focus = cx.focus_handle().tab_stop(true);
        let confirm_focus = cx.focus_handle().tab_stop(true);
        let initial_focus = if let Some(field) = &field {
            field.read(cx).focus_handle(cx)
        } else {
            cancel_focus.clone()
        };
        let target = self
            .files
            .scope
            .as_ref()
            .map(|scope| scope.root().join(action.path()))
            .unwrap_or_default();
        let title = message(action.label());
        let width = (w.viewport_size().width - px(32.)).clamp(px(260.), px(500.));
        let owner = cx.entity().downgrade();
        w.open_alert_dialog(cx, move |alert, _, _| {
            let owner = owner.clone();
            let field = field.clone();
            let action = action.clone();
            let entry = entry.clone();
            let body = div()
                .flex()
                .flex_col()
                .gap_2()
                .child(Label::new(path_label(&target)))
                .when_some(field.clone(), |d, field| {
                    d.child(Input::new(&field).aria_label(message(if action.is_name() {
                        "files_name"
                    } else {
                        "files_destination"
                    })))
                });
            let confirm_label = action.label();
            let confirm = move |w: &mut Window, cx: &mut App| {
                let input = field
                    .as_ref()
                    .map(|field| field.read(cx).value().to_string())
                    .unwrap_or_default();
                owner
                    .update(cx, |this, cx| {
                        if this.file_navigation_busy() || this.files.generation != generation {
                            return false;
                        }
                        this.execute_file_action(action.clone(), entry.clone(), input, w, cx);
                        true
                    })
                    .unwrap_or(false)
            };
            let keyboard_confirm = confirm.clone();
            let confirm_button_focus = confirm_focus.clone();
            let cancel_button_focus = cancel_focus.clone();
            alert
                .title(title.clone())
                .width(width)
                .description(body)
                .on_ok(move |_, w, cx| {
                    cancel_button_focus.is_focused(w)
                        || confirm_button_focus.is_focused(w) && keyboard_confirm(w, cx)
                })
                .footer(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .justify_end()
                        .child(
                            button("files-op-cancel", "diff_cancel")
                                .track_focus(&cancel_focus)
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            button("files-op-confirm", confirm_label)
                                .track_focus(&confirm_focus)
                                .on_click(move |_, w, cx| {
                                    if confirm(w, cx) {
                                        w.close_dialog(cx);
                                    }
                                }),
                        ),
                )
        });
        w.on_next_frame(move |w, cx| {
            if w.has_active_dialog(cx) {
                w.focus(&initial_focus, cx);
            }
        });
    }

    fn execute_file_action(
        &mut self,
        action: FileAction,
        entry: Option<ExpectedFile>,
        input: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scope) = self.files.scope.clone() else {
            return;
        };
        let value = Path::new(&input);
        let valid_name = matches!(value.components().next(), Some(std::path::Component::Normal(name)) if value.as_os_str() == name);
        let target = match &action {
            FileAction::Create(parent, _) if valid_name => parent.join(value),
            FileAction::Rename(source) if valid_name => source.with_file_name(value),
            FileAction::Copy(_) | FileAction::Move(_) if !input.is_empty() => value.to_owned(),
            FileAction::Trash(source) => source.clone(),
            _ => {
                self.files.retry = Some((action, entry, input));
                self.files.notice = Some(message("files_invalid_name"));
                cx.notify();
                return;
            }
        };
        self.files.writing = true;
        self.files.retry = None;
        let generation = self.files.generation;
        let work = action.clone();
        let dest = target.clone();
        let snapshot = entry.clone();
        let task = cx.background_executor().spawn(async move {
            if let Some(entry) = snapshot
                && !entry.matches(&scope, work.path())?
            {
                return Err(io::Error::other("stale directory entry"));
            }
            work.execute(&scope, &dest)
        });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.files.writing = false;
                if generation != this.files.generation {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => {
                        this.files.notice = Some(message("files_done"));
                        let changed_source = matches!(
                            action,
                            FileAction::Rename(_) | FileAction::Move(_) | FileAction::Trash(_)
                        );
                        this.refresh_files_after_write(
                            std::iter::once(target.as_path())
                                .chain(changed_source.then(|| action.path())),
                            cx,
                        );
                        if changed_source
                            && let Some(relative) = this.files.document.as_ref().and_then(|doc| {
                                doc.path
                                    .strip_prefix(action.path())
                                    .ok()
                                    .map(Path::to_owned)
                            })
                        {
                            this.files.set_document(None, cx);
                            this.files.markdown.invalidate(cx);
                            this.files.ignore.invalidate();
                            if !matches!(action, FileAction::Trash(_)) {
                                let moved = if relative.as_os_str().is_empty() {
                                    target
                                } else {
                                    target.join(relative)
                                };
                                this.read_file(moved, None, w, cx);
                            }
                        }
                    }
                    Err(error) => {
                        this.files.notice = Some(failed(error));
                        this.files.retry = Some((action, entry, input));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
#[path = "files/tests.rs"]
mod tests;
