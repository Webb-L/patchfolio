use super::*;
use crate::{
    files::{ReplacePreview, SearchMode},
    ui::{
        diff::diff_column_advance,
        preview::{self, HorizontalPan},
    },
};
use gpui_kit::component::{
    Selectable, checkbox::Checkbox, scroll::ScrollableElement, tooltip::Tooltip,
};
use std::{cell::Cell, rc::Rc};

const MAX_SEARCH_HITS: usize = 10_000;
const REPLACEMENT_ROW_HEIGHT: f32 = 32.;

struct SearchFields {
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    replacements_focus: FocusHandle,
    replacements_scroll: UniformListScrollHandle,
    diff_scroll: ListState,
    diff_x: Rc<Cell<Pixels>>,
}

#[derive(Default)]
pub(super) struct SearchPage {
    fields: Option<SearchFields>,
    pub(super) open: bool,
    contents: bool,
    include_ignored: bool,
    query: String,
    revision: u64,
    request: Option<Arc<AtomicBool>>,
    hits: Vec<SearchHit>,
    cursor: usize,
    replacing: bool,
    preparing: bool,
    previews: Vec<Replacement>,
    detail: usize,
    apply: Option<Arc<AtomicBool>>,
    notice: Option<SharedString>,
    errors: Vec<(PathBuf, String)>,
    pub(super) after_cancel: Option<AfterSave>,
}

struct Replacement {
    preview: Arc<ReplacePreview>,
    max_columns: usize,
    checked: bool,
    result: Option<SharedString>,
}

impl Drop for SearchPage {
    fn drop(&mut self) {
        self.invalidate();
    }
}

impl SearchPage {
    pub(super) fn hide(&mut self) {
        self.open = false;
        if self.request.is_some() {
            cancel(&mut self.request);
            self.revision = self.revision.wrapping_add(1);
            self.preparing = false;
            self.notice = Some(message("files_stopped"));
        }
    }

    fn fields(&self) -> &SearchFields {
        self.fields.as_ref().expect("search initialized")
    }

    fn show_replacement(&mut self, index: usize) {
        self.detail = index;
        self.fields().diff_x.set(px(0.));
        let lines = self
            .previews
            .get(index)
            .map_or(0, |item| item.preview.diff.len());
        self.fields()
            .diff_scroll
            .reset_with_uniform_height(lines, px(20.));
    }

    pub(super) fn invalidate_results(&mut self) {
        cancel(&mut self.request);
        self.query.clear();
        self.hits.clear();
        self.previews.clear();
        self.errors.clear();
        self.preparing = false;
        self.notice = None;
        self.cursor = 0;
        self.detail = 0;
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn invalidate(&mut self) {
        self.invalidate_results();
        cancel(&mut self.apply);
        self.after_cancel = None;
    }

    pub(super) fn applying(&self) -> bool {
        self.apply.is_some()
    }

    pub(super) fn feedback(&self) -> (bool, Option<SharedString>) {
        (
            self.request.is_some() || self.applying(),
            self.notice.clone(),
        )
    }

    pub(super) fn cancel_apply(
        &mut self,
        then: impl FnOnce(&mut FolderView, &mut Window, &mut Context<FolderView>) + 'static,
    ) -> bool {
        if let Some(request) = &self.apply {
            request.store(true, Ordering::Release);
            self.after_cancel = Some(Box::new(then));
            true
        } else {
            false
        }
    }
}

impl FolderView {
    pub(super) fn setup_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let query = cx.new(|cx| InputState::new(w, cx));
        let replacement = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe(&query, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change if !this.files.writing => {
                this.files.search.invalidate_results();
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.launch_file_search(cx),
            _ => {}
        })
        .detach();
        cx.subscribe(&replacement, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && !this.files.writing {
                this.files.search.revision = this.files.search.revision.wrapping_add(1);
                cancel(&mut this.files.search.request);
                this.files.search.previews.clear();
                this.files.search.errors.clear();
                this.files.search.preparing = false;
                cx.notify();
            }
        })
        .detach();
        preview::observe_wrapping(cx, |this| {
            if let Some(fields) = &this.files.search.fields {
                fields.diff_scroll.remeasure();
            }
        });
        self.files.search.fields = Some(SearchFields {
            query,
            replacement,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            replacements_focus: cx.focus_handle().tab_stop(true),
            replacements_scroll: UniformListScrollHandle::new(),
            diff_scroll: preview::rows(),
            diff_x: Rc::default(),
        });
    }

    pub(in crate::ui) fn start_file_search(
        &mut self,
        contents: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_navigation_busy() {
            return;
        }
        self.ensure_files_scope(w, cx);
        let search = &mut self.files.search;
        if search.contents != contents {
            search.invalidate_results();
            search.replacing = false;
        }
        search.contents = contents;
        search.open = true;
        self.files.tree_hidden = true;
        search
            .fields()
            .query
            .update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    fn close_file_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.files.search.open || self.files.writing {
            return;
        }
        self.files.search.open = false;
        self.files.search.invalidate_results();
        if self.files.document.is_some() {
            self.focus_file_document(w, cx);
        } else {
            self.files.tree_hidden = false;
            w.focus(self.files.tree_focus(), cx);
        }
        cx.notify();
    }

    fn launch_file_search(&mut self, cx: &mut Context<Self>) {
        if !self.files.search.open || self.file_navigation_busy() {
            return;
        }
        let Some(scope) = self.files.scope.clone() else {
            return;
        };
        let state = &mut self.files.search;
        let query = state.fields().query.read(cx).value().to_string();
        state.invalidate_results();
        if query.is_empty() {
            cx.notify();
            return;
        }
        state.query = query.clone();
        let mode = if state.contents {
            SearchMode::Content
        } else {
            SearchMode::Names
        };
        let ignored = state.include_ignored;
        let revision = state.revision;
        let generation = self.files.generation;
        let token = Arc::new(AtomicBool::new(false));
        state.request = Some(token.clone());
        let worker_flag = token.clone();
        let (sender, receiver) = async_channel::bounded(4);
        let task = cx.background_executor().spawn(async move {
            let mut chunk = Vec::with_capacity(64);
            let mut count = 0;
            let mut truncated = false;
            let result = scope.search(&query, mode, ignored, &worker_flag, |hit| {
                if count == MAX_SEARCH_HITS {
                    truncated = true;
                    return false;
                }
                count += 1;
                chunk.push(hit);
                if count == 1 || chunk.len() == 64 {
                    sender.send_blocking(std::mem::take(&mut chunk)).is_ok()
                } else {
                    true
                }
            });
            if !chunk.is_empty() && !worker_flag.load(Ordering::Acquire) {
                let _ = sender.send_blocking(chunk);
            }
            result.map(|()| truncated)
        });
        cx.spawn(async move |view, cx| {
            while let Ok(batch) = receiver.recv().await {
                if token.load(Ordering::Acquire) {
                    return;
                }
                if view
                    .update(cx, |this, cx| {
                        if this.files.generation == generation
                            && this.files.search.revision == revision
                        {
                            this.files.search.hits.extend(batch);
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                let state = &mut this.files.search;
                if this.files.generation != generation || state.revision != revision {
                    return;
                }
                state.request = None;
                state.notice = match result {
                    Ok(true) => Some(message("files_search_limit")),
                    Ok(false) if state.hits.is_empty() => Some(message("path_search_empty")),
                    Ok(false) => None,
                    Err(error) => Some(failed(error)),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn prepare_replace(&mut self, cx: &mut Context<Self>) {
        if self.file_navigation_busy() {
            return;
        }
        let Some(scope) = self.files.scope.clone() else {
            return;
        };
        let search = &mut self.files.search;
        if search.query.is_empty()
            || search.request.is_some()
            || search.hits.is_empty()
            || search.preparing
        {
            return;
        }
        let query = search.query.clone();
        let replacement = search.fields().replacement.read(cx).value().to_string();
        let mut hits = BTreeMap::new();
        for hit in search.hits.iter().filter(|hit| !hit.is_read_only()) {
            hits.entry(hit.path.clone()).or_insert_with(|| hit.clone());
        }
        if hits.is_empty() {
            return;
        }
        search.preparing = true;
        search.notice = None;
        search.revision = search.revision.wrapping_add(1);
        let revision = search.revision;
        let generation = self.files.generation;
        let token = Arc::new(AtomicBool::new(false));
        search.request = Some(token.clone());
        let worker = token.clone();
        let task = cx.background_executor().spawn(async move {
            let mut previews = Vec::new();
            let mut errors = Vec::new();
            for (path, hit) in hits {
                if worker.load(Ordering::Acquire) {
                    break;
                }
                match scope.preview_replace(&hit, &query, &replacement) {
                    Ok(preview) if !preview.diff.is_empty() => previews.push(Replacement {
                        max_columns: preview
                            .diff
                            .iter()
                            .map(|line| line.len())
                            .max()
                            .unwrap_or(0),
                        preview: Arc::new(preview),
                        checked: false,
                        result: None,
                    }),
                    Ok(_) => {}
                    Err(error) => errors.push((path, error.to_string())),
                }
            }
            (previews, errors)
        });
        cx.spawn(async move |view, cx| {
            let (previews, errors) = task.await;
            let _ = view.update(cx, |this, cx| {
                let search = &mut this.files.search;
                if this.files.generation != generation
                    || search.revision != revision
                    || token.load(Ordering::Acquire)
                {
                    return;
                }
                search.request = None;
                search.preparing = false;
                let detail = search
                    .previews
                    .get(search.detail)
                    .and_then(|current| {
                        previews
                            .iter()
                            .position(|item| item.preview.path == current.preview.path)
                    })
                    .unwrap_or_default();
                search.previews = previews;
                search.errors = errors;
                search.show_replacement(detail);
                search
                    .fields()
                    .replacements_scroll
                    .scroll_to_item(detail, ScrollStrategy::Nearest);
                if search.previews.is_empty() && search.errors.is_empty() {
                    search.notice = Some(message("path_search_empty"));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_replace(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.file_navigation_busy() || self.files.search.request.is_some() {
            return;
        }
        let selection = self
            .files
            .search
            .previews
            .iter()
            .enumerate()
            .filter(|(_, item)| item.checked && item.result.is_none())
            .map(|(index, item)| (index, item.preview.clone()))
            .collect::<Vec<_>>();
        if selection.is_empty() {
            return;
        }
        let Some(scope) = self.files.scope.as_ref() else {
            return;
        };
        let description = format!(
            "{}\n{}: {}",
            path_label(scope.root()),
            message("files_selected"),
            selection.len()
        );
        let generation = self.files.generation;
        let revision = self.files.search.revision;
        let owner = cx.entity().downgrade();
        let selection = Rc::new(selection);
        let cancel_focus = cx.focus_handle().tab_stop(true);
        let apply_focus = cx.focus_handle().tab_stop(true);
        let focus = cancel_focus.clone();
        w.open_alert_dialog(cx, move |alert, _, _| {
            let selection = selection.clone();
            let owner = owner.clone();
            let apply = move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                w.close_dialog(cx);
                let _ = owner.update(cx, |this, cx| {
                    if this.files.generation == generation
                        && this.files.search.revision == revision
                        && !this.file_navigation_busy()
                    {
                        this.apply_replacements((*selection).clone(), w, cx);
                    }
                });
            };
            let confirm_cancel = cancel_focus.clone();
            let confirm_apply = apply_focus.clone();
            let apply_by_key = apply.clone();
            alert
                .title(message("files_apply_replace"))
                .description(description.clone())
                .on_ok(move |event, w, cx| {
                    if confirm_cancel.is_focused(w) {
                        return true;
                    }
                    if confirm_apply.is_focused(w) {
                        apply_by_key(event, w, cx);
                    }
                    false
                })
                .footer(
                    div()
                        .flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            button("files-replace-cancel", "diff_cancel")
                                .track_focus(&cancel_focus)
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            button("files-replace-confirm", "files_apply_replace")
                                .track_focus(&apply_focus)
                                .on_click(apply),
                        ),
                )
        });
        w.on_next_frame(move |w, cx| {
            if w.has_active_dialog(cx) {
                w.focus(&focus, cx);
            }
        });
    }

    fn apply_replacements(
        &mut self,
        selection: Vec<(usize, Arc<ReplacePreview>)>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scope) = self.files.scope.clone() else {
            return;
        };
        let dirty = self
            .files
            .document
            .as_ref()
            .filter(|_| self.files.dirty(cx))
            .map(|doc| doc.path.clone());
        let active = self.files.document.as_ref().map(|doc| doc.path.clone());
        let generation = self.files.generation;
        let revision = self.files.search.revision;
        let request = Arc::new(AtomicBool::new(false));
        self.files.search.apply = Some(request.clone());
        self.files.writing = true;
        let (send, receive) = async_channel::bounded(4);
        let task = cx.background_executor().spawn(async move {
            for (index, preview) in selection {
                if request.load(Ordering::Acquire) {
                    break;
                }
                let path = preview.path.clone();
                let applied = if dirty.as_ref() == Some(&path) {
                    Ok(None)
                } else {
                    scope
                        .apply_replacement(&preview)
                        .map(|doc| Some((active.as_ref() == Some(&path)).then_some(doc)))
                };
                if send.send_blocking((index, path, applied)).is_err() {
                    break;
                }
            }
        });
        cx.spawn_in(w, async move |view, cx| {
            let mut changed_dirs = BTreeSet::new();
            while let Ok((index, path, result)) = receive.recv().await {
                let _ = view.update_in(cx, |this, w, cx| {
                    if this.files.generation != generation || this.files.search.revision != revision
                    {
                        return;
                    }
                    let status = match result {
                        Ok(None) => message("files_skip_dirty"),
                        Ok(Some(current)) => {
                            if let Some(current) = current
                                && let Some(doc) = &this.files.document
                            {
                                let text = current.text.clone();
                                this.files.set_document(
                                    Some(Document {
                                        path: doc.path.clone(),
                                        generation: doc.generation,
                                        content: Arc::new(DocumentContent::Text(current)),
                                    }),
                                    cx,
                                );
                                this.load_editor_text(text, None, w, cx);
                            }
                            if let Some(parent) = path.parent() {
                                changed_dirs.insert(parent.to_owned());
                            }
                            message("files_done")
                        }
                        Err(error) => failed(error),
                    };
                    if let Some(item) = this.files.search.previews.get_mut(index) {
                        item.result = Some(status);
                        item.checked = false;
                    }
                    cx.notify();
                });
            }
            task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.files.writing = false;
                if this.files.generation == generation && this.files.search.revision == revision {
                    this.reload_file_dirs(changed_dirs, cx);
                    let search = &mut this.files.search;
                    let stopped = search
                        .apply
                        .take()
                        .is_some_and(|request| request.load(Ordering::Acquire));
                    search.query.clear();
                    search.hits.clear();
                    if stopped {
                        search.notice = Some(message("files_stopped"));
                    }
                    if let Some(after) = search.after_cancel.take() {
                        let next = Rc::new(RefCell::new(Some(after)));
                        let deferred = next.clone();
                        if !this.guard_files(w, cx, move |this, w, cx| {
                            if let Some(after) = deferred.borrow_mut().take() {
                                after(this, w, cx);
                            }
                        }) && let Some(after) = next.borrow_mut().take()
                        {
                            after(this, w, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn search_row_menu(
        &self,
        hit: SearchHit,
        cx: &Context<Self>,
    ) -> impl Fn(
        gpui_kit::component::menu::PopupMenu,
        &mut Window,
        &mut Context<gpui_kit::component::menu::PopupMenu>,
    ) -> gpui_kit::component::menu::PopupMenu
    + 'static
    + use<> {
        let generation = self.files.generation;
        let revision = self.files.search.revision;
        let owner = cx.entity().downgrade();
        move |menu, _, _| {
            let hit = hit.clone();
            menu.item(context_menu::target_item(
                message("files_open"),
                true,
                owner.clone(),
                move |this, w, cx| {
                    if this.files.generation != generation || this.files.search.revision != revision
                    {
                        return false;
                    }
                    this.navigate_file(hit.path.clone(), Some(hit.clone()), w, cx);
                    true
                },
            ))
        }
    }

    fn search_list_key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let search = &mut self.files.search;
        let Some(hit) = search.hits.get(search.cursor).cloned() else {
            return;
        };
        match event.keystroke.key.as_str() {
            "up" => search.cursor = search.cursor.saturating_sub(1),
            "down" => search.cursor = (search.cursor + 1).min(search.hits.len() - 1),
            "enter" => {
                self.navigate_file(hit.path.clone(), Some(hit), w, cx);
            }
            _ if context_menu::is_trigger(event) => {
                let anchor = context_menu::list_anchor(&search.fields().scroll, search.cursor);
                let build = self.search_row_menu(hit, cx);
                context_menu::show(w, cx, anchor, build);
                cx.stop_propagation();
                return;
            }
            _ => return,
        }
        self.files
            .search
            .fields()
            .scroll
            .scroll_to_item(self.files.search.cursor, ScrollStrategy::Nearest);
        cx.stop_propagation();
        cx.notify();
    }

    fn replacement_list_key(
        &mut self,
        event: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.files.search;
        let Some(last) = state.previews.len().checked_sub(1) else {
            return;
        };
        if !state.fields().replacements_focus.is_focused(w) || event.keystroke.modifiers.modified()
        {
            return;
        }
        let index = match event.keystroke.key.as_str() {
            "up" => state.detail.saturating_sub(1),
            "down" => (state.detail + 1).min(last),
            "home" => 0,
            "end" => last,
            "space" if !event.is_held && !self.files.writing && state.request.is_none() => {
                let item = &mut state.previews[state.detail];
                if item.result.is_none() {
                    item.checked = !item.checked;
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            _ => return,
        };
        if index != state.detail {
            state.show_replacement(index);
        }
        state
            .fields()
            .replacements_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
        cx.stop_propagation();
        cx.notify();
    }

    fn replacement_rows(
        &self,
        range: std::ops::Range<usize>,
        w: &Window,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let state = &self.files.search;
        let active = state.request.is_some() || state.apply.is_some();
        range
            .filter_map(|index| {
                let row = div()
                    .id(("files-replace-entry", index))
                    .role(Role::ListItem)
                    .flex()
                    .h(px(REPLACEMENT_ROW_HEIGHT))
                    .px_4()
                    .gap_2()
                    .items_center();
                let Some(item) = state.previews.get(index) else {
                    let (path, error) = state.errors.get(index - state.previews.len())?;
                    let text = format!("{} · {error}", path_label(path));
                    return Some(
                        row.aria_label(text.clone())
                            .child(Label::new(text).truncate())
                            .into_any_element(),
                    );
                };
                let path = path_label(&item.preview.path);
                Some(
                    row.aria_label(path.clone())
                        .when(
                            index == state.detail
                                && state.fields().replacements_focus.is_focused(w),
                            |row| row.aria_active_descendant(),
                        )
                        .child(
                            Checkbox::new(("files-replace-select", index))
                                .accessibility_label(path.clone())
                                .checked(item.checked)
                                .disabled(active || self.files.writing || item.result.is_some())
                                .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                    if let Some(item) = this.files.search.previews.get_mut(index) {
                                        item.checked = *checked;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("files-replace-row", index))
                                .small()
                                .ghost()
                                .flex_1()
                                .min_w_0()
                                .justify_start()
                                .child(Label::new(path.clone()).w_full().min_w_0().truncate())
                                .tooltip(path.clone())
                                .accessibility_label(path)
                                .selected(index == state.detail)
                                .toggled(index == state.detail)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.files.search.detail != index {
                                        this.files.search.show_replacement(index);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id(("files-replace-result", index))
                                .flex_none()
                                .w(relative(0.4))
                                .when_some(item.result.clone(), |cell, status| {
                                    cell.tooltip({
                                        let status = status.clone();
                                        move |w, cx| Tooltip::new(status.clone()).build(w, cx)
                                    })
                                    .child(Label::new(status).truncate())
                                }),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    pub(super) fn file_search_panel(&self, cx: &Context<Self>) -> AnyElement {
        let state = &self.files.search;
        let fields = state.fields();
        let active = state.request.is_some() || state.apply.is_some();
        let writing = self.files.writing;
        let key = if state.contents {
            "files_find_content"
        } else {
            "files_quick_open"
        };
        let top = Toolbar::new("files-search-toolbar")
            .aria_label(message(key))
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(
                Button::new("files-search-back")
                    .ghost()
                    .icon(IconName::ArrowLeft)
                    .label(message("back"))
                    .disabled(writing)
                    .on_click(cx.listener(|this, _, w, cx| this.close_file_search(w, cx))),
            )
            .child(
                div().flex_1().min_w(px(160.)).child(
                    Input::new(&fields.query)
                        .prefix(Icon::new(IconName::Search).small())
                        .readonly(writing)
                        .aria_label(message(key)),
                ),
            )
            .child(
                Button::new("files-search-start")
                    .when(state.replacing, |button| button.outline())
                    .when(!state.replacing, |button| button.primary())
                    .label(message(key))
                    .disabled(writing || self.files.scope.is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.launch_file_search(cx))),
            )
            .child(
                Button::new("files-search-stop")
                    .ghost()
                    .label(message("files_stop"))
                    .disabled(!active)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let search = &mut this.files.search;
                        if let Some(apply) = &search.apply {
                            apply.store(true, Ordering::Release);
                        } else {
                            search.invalidate_results();
                            search.notice = Some(message("files_stopped"));
                        }
                        cx.notify();
                    })),
            );
        let options = Toolbar::new("files-search-options")
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                Checkbox::new("files-search-ignored")
                    .checked(state.include_ignored)
                    .disabled(writing)
                    .label(message("files_include_ignored"))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.files.search.include_ignored = *checked;
                        this.launch_file_search(cx);
                    })),
            )
            .when(state.contents, |d| {
                d.child(
                    Button::new("files-replace-toggle")
                        .small()
                        .ghost()
                        .label(message("files_replace"))
                        .selected(state.replacing)
                        .toggled(state.replacing)
                        .disabled(writing)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.files.search.replacing = !this.files.search.replacing;
                            cx.notify();
                        })),
                )
            });
        let hits = div()
            .id("files-search-list")
            .role(Role::List)
            .track_focus(&fields.focus)
            .flex_1()
            .min_h_0()
            .relative()
            .px_3()
            .py_2()
            .on_key_down(cx.listener(Self::search_list_key))
            .child(
                uniform_list(
                    "files-search-hits",
                    state.hits.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|index| {
                                this.files.search.hits.get(index).map(|hit| {
                                    let path = path_label(&hit.path);
                                    let location = match hit.line.zip(hit.column) {
                                        Some((line, column)) => format!("{path}:{line}:{column}"),
                                        None => path,
                                    };
                                    let text = match hit.line {
                                        Some(_) => format!("{location} · {}", hit.snippet),
                                        None => location.clone(),
                                    };
                                    let release = hit.clone();
                                    context_menu::attach(
                                        Button::new(("files-search-hit", index))
                                            .ghost()
                                            .h(px(34.))
                                            .w_full()
                                            .justify_start()
                                            .tab_stop(false)
                                            .selected(this.files.search.cursor == index)
                                            .toggled(this.files.search.cursor == index)
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_3()
                                                    .w_full()
                                                    .min_w_0()
                                                    .child(
                                                        Label::new(location)
                                                            .min_w_0()
                                                            .when(hit.line.is_some(), |label| {
                                                                label
                                                                    .w(relative(0.36))
                                                                    .max_w(px(280.))
                                                                    .flex_shrink_0()
                                                            })
                                                            .truncate(),
                                                    )
                                                    .when(hit.line.is_some(), |row| {
                                                        row.child(
                                                            Label::new(hit.snippet.clone())
                                                                .min_w_0()
                                                                .flex_1()
                                                                .font_family(
                                                                    cx.theme()
                                                                        .mono_font_family
                                                                        .clone(),
                                                                )
                                                                .text_size(px(12.))
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                                .truncate(),
                                                        )
                                                    }),
                                            )
                                            .tooltip(text.clone())
                                            .accessibility_label(text)
                                            .on_click(cx.listener(move |this, _, w, cx| {
                                                this.files.search.cursor = index;
                                                this.navigate_file(
                                                    release.path.clone(),
                                                    Some(release.clone()),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                        this.search_row_menu(hit.clone(), cx),
                                    )
                                    .into_any_element()
                                })
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&fields.scroll)
                .size_full(),
            )
            .vertical_scrollbar(&fields.scroll);
        let mut panel = div()
            .id("files-search")
            .flex()
            .flex_col()
            .min_h_0()
            .min_w_0()
            .flex_1()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
                if event.keystroke.key == "escape"
                    && !event.is_held
                    && !w.has_active_dialog(cx)
                    && !context_menu::is_open(w, cx)
                {
                    this.close_file_search(w, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .child(top)
                    .child(options),
            );
        if state.replacing {
            let replaceable = state.hits.iter().any(|hit| !hit.is_read_only());
            let has_read_only = state.hits.iter().any(SearchHit::is_read_only);
            panel = panel.child(
                Toolbar::new("files-replace-toolbar")
                    .aria_label(message("files_replace"))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .when(has_read_only, |bar| {
                        bar.child(
                            Label::new(message("files_large_replace_unavailable"))
                                .text_color(cx.theme().muted_foreground),
                        )
                    })
                    .child(
                        div().min_w(px(130.)).flex_1().child(
                            Input::new(&fields.replacement)
                                .readonly(writing)
                                .aria_label(message("files_replacement")),
                        ),
                    )
                    .child(
                        Button::new("files-preview-replace")
                            .outline()
                            .label(message("files_preview_replace"))
                            .disabled(writing || active || !replaceable)
                            .on_click(cx.listener(|this, _, _, cx| this.prepare_replace(cx))),
                    )
                    .child(
                        Button::new("files-apply-replace")
                            .primary()
                            .label(message("files_apply_replace"))
                            .disabled(
                                active
                                    || writing
                                    || !state
                                        .previews
                                        .iter()
                                        .any(|item| item.checked && item.result.is_none()),
                            )
                            .on_click(cx.listener(|this, _, w, cx| this.confirm_replace(w, cx))),
                    ),
            );
            if !state.previews.is_empty() || !state.errors.is_empty() {
                let count = state.previews.len() + state.errors.len();
                let rows = div()
                    .id("files-replacement-list")
                    .role(Role::List)
                    .aria_label(message("files_preview_replace"))
                    .when(!state.previews.is_empty(), |rows| {
                        rows.track_focus(&fields.replacements_focus)
                            .on_key_down(cx.listener(Self::replacement_list_key))
                    })
                    .relative()
                    .h(px(REPLACEMENT_ROW_HEIGHT * count.min(5) as f32))
                    .child(
                        uniform_list(
                            "files-replacement-rows",
                            count,
                            cx.processor(|this, range, w, cx| this.replacement_rows(range, w, cx)),
                        )
                        .track_scroll(&fields.replacements_scroll)
                        .size_full(),
                    )
                    .vertical_scrollbar(&fields.replacements_scroll);
                panel = panel
                    .child(rows)
                    .when_some(state.previews.get(state.detail), |d, item| {
                        let text = item.preview.clone();
                        let wrap = preview::wrapping(cx);
                        let horizontal = (!wrap).then(|| {
                            HorizontalPan::new(
                                &fields.diff_scroll,
                                &fields.diff_x,
                                diff_column_advance(cx) * item.max_columns as f32,
                                px(32.),
                                false,
                            )
                        });
                        let row_pan = horizontal.clone();
                        d.child(
                            div()
                                .id("files-replacement-diff")
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .min_w_0()
                                .border_t_1()
                                .border_color(cx.theme().border)
                                .bg(cx.theme().sidebar)
                                .child(
                                    div()
                                        .id("files-replacement-pan")
                                        .relative()
                                        .flex_1()
                                        .min_h_0()
                                        .min_w_0()
                                        .when_some(horizontal.clone(), |d, pan| {
                                            d.on_scroll(move |e, w, cx| pan.wheel(e, w, cx))
                                        })
                                        .child(
                                            list(fields.diff_scroll.clone(), move |index, _, _| {
                                                let Some(line) = text.diff.get(index) else {
                                                    return Empty.into_any_element();
                                                };
                                                div()
                                                    .id(("replace-preview-line", index))
                                                    .px_4()
                                                    .min_h(px(20.))
                                                    .overflow_hidden()
                                                    .when_some(row_pan.clone(), |row, pan| {
                                                        row.on_scroll(move |e, w, cx| {
                                                            pan.wheel(e, w, cx)
                                                        })
                                                    })
                                                    .child(
                                                        div()
                                                            .relative()
                                                            .when_some(
                                                                row_pan.as_ref(),
                                                                |d, pan| {
                                                                    d.whitespace_nowrap()
                                                                        .left(-pan.position())
                                                                },
                                                            )
                                                            .child(line.clone()),
                                                    )
                                                    .into_any_element()
                                            })
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(13.))
                                            .size_full(),
                                        )
                                        .vertical_scrollbar(&fields.diff_scroll)
                                        .when_some(horizontal, |d, pan| {
                                            d.horizontal_scrollbar(&pan)
                                        }),
                                ),
                        )
                    });
                return panel.into_any_element();
            }
        }
        panel.child(hits).into_any_element()
    }
}
