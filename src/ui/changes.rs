use super::{
    context_menu::{self, attach, copy_item, target_item},
    diff::{LONG_LINE_BYTES, describe, file_path, line_cell},
    message,
    organization::OpenOrganization,
    panel_feedback,
};
use crate::git::{
    GitError,
    changes::{Change, Changes, Review, Scope, Side},
    diff::{DiffLine, FileDiff},
    repository::{RefreshQueue, Worktree, WriteError},
};
use gpui_kit::{
    base::Toolbar,
    component::{
        ActiveTheme, Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        input::{Textarea, TextareaState},
        label::Label,
        menu::{PopupMenu, PopupMenuItem},
        scroll::ScrollableElement,
        skeleton::Skeleton,
    },
    prelude::*,
    *,
};
use rust_i18n::t;
use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy)]
enum PreviewRow {
    Hunk(usize),
    Lines(usize, Option<usize>, Option<usize>),
}

#[derive(Default)]
struct PreviewRows {
    unified: Vec<PreviewRow>,
    paired: Vec<PreviewRow>,
}

impl PreviewRows {
    fn build(review: &Review, cancel: &AtomicBool) -> Result<Self, GitError> {
        let mut rows = Self::default();
        if let FileDiff::Text(hunks) = review.diff() {
            for (h, hunk) in hunks.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(GitError::Cancelled);
                }
                rows.unified.push(PreviewRow::Hunk(h));
                rows.paired.push(PreviewRow::Hunk(h));
                rows.unified
                    .extend((0..hunk.lines.len()).map(|i| PreviewRow::Lines(h, Some(i), None)));
                rows.paired.extend(
                    hunk.paired_indices()
                        .into_iter()
                        .map(|(a, b)| PreviewRow::Lines(h, a, b)),
                );
            }
        }
        Ok(rows)
    }

    fn get(&self, paired: bool) -> &[PreviewRow] {
        if paired { &self.paired } else { &self.unified }
    }
}

pub(super) struct ChangesView {
    tree: Worktree,
    queue: RefreshQueue,
    changes: Option<Arc<Changes>>,
    summary_current: bool,
    pick: Option<(Side, Change)>,
    review: Option<Arc<Review>>,
    rows: PreviewRows,
    scope: Option<Scope>,
    draft: Entity<TextareaState>,
    confirmation: Option<Arc<Changes>>,
    notice: Option<(&'static str, String)>,
    read: Option<Arc<AtomicBool>>,
    writing: bool,
    tree_writing: bool,
    paired: bool,
    expanded: bool,
    scroll: UniformListScrollHandle,
    preview_focus: FocusHandle,
}

fn side_key(side: Side) -> &'static str {
    match side {
        Side::Unstaged => "changes_unstaged",
        Side::Staged => "changes_staged",
    }
}

impl EventEmitter<OpenOrganization> for ChangesView {}

impl ChangesView {
    pub(super) fn new(
        tree: Worktree,
        queue: RefreshQueue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 4));
        Self {
            tree,
            queue,
            changes: None,
            summary_current: false,
            pick: None,
            review: None,
            rows: Default::default(),
            scope: None,
            draft,
            confirmation: None,
            notice: None,
            read: None,
            writing: false,
            tree_writing: false,
            paired: false,
            expanded: false,
            scroll: UniformListScrollHandle::new(),
            preview_focus: cx.focus_handle().tab_stop(true),
        }
    }

    pub(super) fn show_summary(&mut self, cx: &mut Context<Self>) {
        cancel_read(&mut self.read);
        self.pick = None;
        self.review = None;
        self.rows = Default::default();
        self.scope = None;
        self.confirmation = None;
        self.expanded = false;
        cx.notify();
    }

    pub(super) fn refresh_preview(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.writing {
            return;
        }
        self.summary_current = false;
        if visible {
            self.load_preview(cx);
        } else {
            cancel_read(&mut self.read);
            self.review = None;
            self.rows = Default::default();
        }
        cx.notify();
    }

    pub(super) fn has_summary(&self) -> bool {
        self.summary_current
    }

    pub(super) fn needs_recovery(&self) -> bool {
        self.changes
            .as_ref()
            .is_some_and(|changes| changes.commit_blocked())
    }

    pub(super) fn set_summary(
        &mut self,
        summary: Option<Result<Changes, GitError>>,
        cx: &mut Context<Self>,
    ) {
        if self.writing {
            return;
        }
        let summary = match summary {
            Some(Ok(summary)) => Some(Arc::new(summary)),
            Some(Err(error)) => {
                self.confirmation = None;
                self.notice = Some(("changes_read_error", error.to_string()));
                None
            }
            None => None,
        };
        if self.confirmation.as_ref().is_some_and(|old| {
            summary
                .as_ref()
                .is_none_or(|current| !old.same_commit_target(current))
        }) {
            self.confirmation = None;
            self.notice = Some(("changes_stale", String::new()));
        }
        self.summary_current = summary.is_some();
        if let Some(summary) = summary {
            self.changes = Some(summary);
        }
        cx.notify();
    }

    fn load_preview(&mut self, cx: &mut Context<Self>) {
        cancel_read(&mut self.read);
        let Some((side, file)) = self.pick.clone() else {
            return;
        };
        let flag = Arc::new(AtomicBool::new(false));
        self.read = Some(flag.clone());
        let tree = self.tree.clone();
        let worker_flag = flag.clone();
        let task = cx.background_executor().spawn(async move {
            let review = file.review(&tree, side, &worker_flag)?;
            let rows = match &review {
                Some(review) => PreviewRows::build(review, &worker_flag)?,
                None => PreviewRows::default(),
            };
            Ok::<_, GitError>((review, rows))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if !this
                    .read
                    .as_ref()
                    .is_some_and(|read| Arc::ptr_eq(read, &flag))
                {
                    return;
                }
                this.read = None;
                match result {
                    Ok((view, rows)) => {
                        let stale = (this.review.is_some()
                            && this.review.as_deref() != view.as_ref())
                            || view.is_none();
                        if stale {
                            this.scope = None;
                            this.notice = Some(("changes_stale", String::new()));
                        }
                        this.review = view.map(Arc::new);
                        this.rows = rows;
                    }
                    Err(e) => {
                        this.notice = Some(("changes_read_error", e.to_string()));
                        this.review = None;
                        this.rows = Default::default();
                        this.scope = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn is_writing(&self) -> bool {
        self.writing
    }

    pub(super) fn set_tree_writing(&mut self, busy: bool, cx: &mut Context<Self>) {
        if self.tree_writing != busy {
            self.tree_writing = busy;
            cx.notify();
        }
    }

    pub(super) fn show_folder_file(&mut self, side: Side, file: Change, cx: &mut Context<Self>) {
        if (self.review.is_some() || self.read.is_some())
            && self
                .pick
                .as_ref()
                .is_some_and(|(previous_side, previous_file)| {
                    *previous_side == side && previous_file == &file
                })
        {
            return;
        }
        self.pick = Some((side, file));
        self.review = None;
        self.rows = Default::default();
        self.scroll = UniformListScrollHandle::new();
        self.scope = Some(Scope::File);
        self.notice = None;
        self.confirmation = None;
        if !self.writing {
            self.load_preview(cx);
        } else {
            cx.notify();
        }
    }

    fn write(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        success: &'static str,
        operation: impl FnOnce() -> Result<(), WriteError> + Send + 'static,
        clear_draft: bool,
    ) {
        if self.writing || self.tree_writing {
            return;
        }
        cancel_read(&mut self.read);
        self.summary_current = false;
        self.writing = true;
        self.notice = None;
        self.confirmation = None;
        let target = self.pick.clone();
        let task = cx.background_executor().spawn(async move { operation() });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.writing = false;
                let same_pick = this.pick == target;
                if same_pick {
                    this.scope = None;
                }
                this.notice = Some(match result {
                    Ok(()) => {
                        if clear_draft {
                            this.draft.update(cx, |s, cx| s.set_value("", w, cx));
                        }
                        if same_pick {
                            // A complete file can disappear from the selected side.
                            this.pick = None;
                            this.review = None;
                            this.rows = Default::default();
                            this.expanded = false;
                        }
                        (success, String::new())
                    }
                    Err(WriteError::Stale) => ("changes_stale", String::new()),
                    Err(e) => (
                        if clear_draft {
                            "changes_commit_error"
                        } else {
                            "changes_write_error"
                        },
                        e.to_string(),
                    ),
                });
                this.queue.refresh_worktree(&this.tree);
                if !same_pick {
                    this.load_preview(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(review), Some(scope)) = (self.review.clone(), self.scope.clone()) else {
            return;
        };
        self.apply_scope(review, scope, window, cx);
    }

    fn apply_scope(
        &mut self,
        review: Arc<Review>,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read.is_some()
            || self.writing
            || self.tree_writing
            || !review.can_apply()
            || self
                .review
                .as_ref()
                .is_none_or(|current| !Arc::ptr_eq(current, &review))
        {
            return false;
        }
        let queue = self.queue.clone();
        self.write(
            window,
            cx,
            if review.side() == Side::Staged {
                "changes_unstaged_ok"
            } else {
                "changes_staged_ok"
            },
            move || review.apply(scope, &queue),
            false,
        );
        true
    }

    fn scope_menu_item(
        &self,
        scope: Scope,
        cx: &Context<Self>,
    ) -> Option<impl Fn() -> PopupMenuItem + 'static> {
        let review = self.review.as_ref()?.clone();
        if scope != Scope::File && !review.partial() {
            return None;
        }
        let enabled =
            review.can_apply() && !self.writing && !self.tree_writing && self.read.is_none();
        let label = match (review.side(), &scope) {
            (Side::Unstaged, Scope::Lines(_)) => "changes_stage_line",
            (Side::Staged, Scope::Lines(_)) => "changes_unstage_line",
            (Side::Unstaged, Scope::Hunk(_)) => "changes_stage_hunk",
            (Side::Staged, Scope::Hunk(_)) => "changes_unstage_hunk",
            (Side::Unstaged, Scope::File) => "changes_stage_file",
            (Side::Staged, Scope::File) => "changes_unstage_file",
        };
        let view = cx.entity().downgrade();
        Some(move || {
            let review = review.clone();
            let scope = scope.clone();
            target_item(message(label), enabled, view.clone(), move |this, w, cx| {
                this.apply_scope(review.clone(), scope.clone(), w, cx)
            })
        })
    }

    fn commit(&mut self, amend: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.writing || self.tree_writing || !self.summary_current {
            return;
        }
        let Some(changes) = self.changes.clone() else {
            return;
        };
        let message = self.draft.read(cx).value().to_string();
        if message.trim().is_empty() {
            self.notice = Some(("changes_message_required", String::new()));
            window.focus(&self.draft.read(cx).focus_handle(cx), cx);
            cx.notify();
            return;
        }
        let target = if amend {
            let Some(target) = self.confirmation.take() else {
                self.confirmation = Some(changes);
                self.notice = None;
                cx.notify();
                return;
            };
            target
        } else {
            changes
        };
        let queue = self.queue.clone();
        self.write(
            window,
            cx,
            if amend {
                "changes_amended"
            } else {
                "changes_committed"
            },
            move || target.commit(&message, amend, &queue),
            true,
        );
    }

    fn scope_button(
        &self,
        id: ElementId,
        label: String,
        scope: Scope,
        cx: &Context<Self>,
    ) -> Button {
        let selected = self.scope.as_ref() == Some(&scope);
        Button::new(id)
            .small()
            .ghost()
            .label(label)
            .selected(selected)
            .toggled(selected)
            .disabled(self.read.is_some() || self.writing)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.notice = None;
                this.scope = Some(scope.clone());
                cx.notify();
            }))
    }

    fn code_cell(
        &self,
        line: &DiffLine,
        h: usize,
        i: usize,
        numbers: [bool; 2],
        partial: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let cell = line_cell(Some(line), numbers, None, [], cx);
        let name = describe(line);
        let action = partial && (line.old_number.is_none() || line.new_number.is_none());
        let item = action
            .then(|| self.scope_menu_item(Scope::Lines([(h, i)].into()), cx))
            .flatten();
        let copy = (line.content.len() > LONG_LINE_BYTES)
            .then(|| self.review.clone())
            .flatten();
        let has_copy = copy.is_some();
        let menu = move |mut menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
            if let Some(item) = &item {
                menu = menu.item(item());
            }
            if let Some(review) = &copy
                && let FileDiff::Text(hunks) = review.diff()
            {
                let full = String::from_utf8_lossy(&hunks[h].lines[i].content);
                menu = menu.item(copy_item(message("menu_copy_text"), full));
            }
            menu
        };
        if action {
            let id = ElementId::Name(format!("change-line-{h}-{i}").into());
            let selected =
                matches!(&self.scope, Some(Scope::Lines(lines)) if lines.contains(&(h,i)));
            let button = Button::new(id)
                .small()
                .ghost()
                .w_full()
                .child(cell)
                .accessibility_label(name)
                .selected(selected)
                .toggled(selected)
                .disabled(self.writing || self.read.is_some())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.notice = None;
                    let mut lines = match this.scope.take() {
                        Some(Scope::Lines(lines)) => lines,
                        _ => Default::default(),
                    };
                    if !lines.insert((h, i)) {
                        lines.remove(&(h, i));
                    }
                    this.scope = (!lines.is_empty()).then_some(Scope::Lines(lines));
                    cx.notify();
                }));
            div()
                .flex_1()
                .min_w_0()
                .h(px(26.))
                .child(attach(button, menu))
                .into_any_element()
        } else {
            div()
                .id(ElementId::Name(
                    format!("context-{h}-{i}-{}", numbers[0]).into(),
                ))
                .role(Role::Group)
                .flex_1()
                .min_w_0()
                .h(px(24.))
                .flex()
                .child(cell)
                .aria_label(name)
                .when(has_copy, |cell| attach(cell, menu))
                .into_any_element()
        }
    }

    fn preview(&self, paired: bool, compact: bool, cx: &Context<Self>) -> AnyElement {
        let count = self.rows.get(paired).len();
        let panel = div()
            .id("changes-preview")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .when(!compact, |panel| panel.py_1())
            .when(self.pick.is_some(), |panel| {
                panel
                    .role(Role::Table)
                    .aria_label(message("diff_code"))
                    .aria_row_count(count)
                    .track_focus(&self.preview_focus)
                    .border_1()
                    .border_color(transparent_black())
                    .focus_visible(|s| s.border_color(cx.theme().ring))
            });
        if count == 0 {
            if self.pick.is_some() && (self.read.is_some() || self.writing) {
                return panel
                    .child(Skeleton::new().w(relative(0.75)).h(px(26.)).flex_none())
                    .into_any_element();
            }
            let label = match self.review.as_ref().map(|review| review.diff()) {
                None if self.pick.is_some() => return panel.into_any_element(),
                None if self.pick.is_none()
                    && self.changes.as_ref().is_some_and(|changes| {
                        changes.files(Side::Staged).is_empty()
                            && changes.files(Side::Unstaged).is_empty()
                    }) =>
                {
                    "folder_clean"
                }
                None => "changes_pick",
                Some(FileDiff::Binary) => "diff_binary",
                Some(FileDiff::Conflict) => "diff_unmerged",
                Some(FileDiff::Text(_)) => "diff_metadata",
            };
            return panel
                .child(Label::new(message(label)).text_color(cx.theme().muted_foreground))
                .into_any_element();
        }
        panel
            .relative()
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, w, cx| {
                let state = this.scroll.0.borrow();
                let top = ((-state.base_handle.offset().y) / px(26.)).max(0.) as usize;
                let page = (state.base_handle.bounds().size.height / px(26.)).max(1.) as usize;
                drop(state);
                if context_menu::is_trigger(e) {
                    let scope = this
                        .scope
                        .clone()
                        .or_else(|| match *this.rows.get(paired).get(top)? {
                            PreviewRow::Hunk(h) => Some(Scope::Hunk(h)),
                            PreviewRow::Lines(h, Some(line), _)
                            | PreviewRow::Lines(h, _, Some(line)) => {
                                Some(Scope::Lines([(h, line)].into()))
                            }
                            _ => None,
                        })
                        .unwrap_or(Scope::File);
                    if let Some(item) = this.scope_menu_item(scope, cx) {
                        let anchor = context_menu::list_anchor(&this.scroll, top);
                        cx.stop_propagation();
                        context_menu::show(w, cx, anchor, move |menu, _, _| menu.item(item()));
                    }
                    return;
                }
                let next = match e.keystroke.key.as_str() {
                    "up" => top.saturating_sub(1),
                    "down" => top + 1,
                    "pageup" => top.saturating_sub(page),
                    "pagedown" => top + page,
                    "home" => 0,
                    "end" => count - 1,
                    _ => return,
                };
                this.scroll
                    .scroll_to_item_strict(next.min(count - 1), ScrollStrategy::Top);
                cx.notify();
                cx.stop_propagation();
            }))
            .child(
                uniform_list(
                    "change-diff-rows",
                    count,
                    cx.processor(move |this, range, _, cx| this.preview_rows(paired, range, cx)),
                )
                .flex_1()
                .min_h_0()
                .track_scroll(&self.scroll),
            )
            .vertical_scrollbar(&self.scroll)
            .into_any_element()
    }

    fn preview_rows(
        &self,
        paired: bool,
        range: Range<usize>,
        cx: &Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let Some(review) = &self.review else {
            return Vec::new();
        };
        let FileDiff::Text(hunks) = review.diff() else {
            return Vec::new();
        };
        let partial = review.partial();
        range
            .filter_map(|i| {
                let row = div()
                    .id(("change-diff-row", i))
                    .role(Role::Row)
                    .aria_row_index(i)
                    .flex()
                    .items_center()
                    .h(px(26.))
                    .w_full();
                Some(match *self.rows.get(paired).get(i)? {
                    PreviewRow::Hunk(h) => {
                        let title = format!(
                            "{} {} · {}",
                            message("changes_hunk"),
                            h + 1,
                            hunks[h].header
                        );
                        row.bg(cx.theme().muted).when_else(
                            partial,
                            |row| {
                                let button = self.scope_button(
                                    ("change-hunk", h).into(),
                                    title.clone(),
                                    Scope::Hunk(h),
                                    cx,
                                );
                                let item = self.scope_menu_item(Scope::Hunk(h), cx);
                                row.child(attach(button, move |menu, _, _| {
                                    if let Some(item) = &item {
                                        menu.item(item())
                                    } else {
                                        menu
                                    }
                                }))
                            },
                            |row| row.child(Label::new(title.clone()).min_w_0().truncate()),
                        )
                    }
                    PreviewRow::Lines(h, a, b) => {
                        let lines = &hunks[h].lines;
                        if paired {
                            row.children([(a, [true, false]), (b, [false, true])].map(
                                |(index, numbers)| match index {
                                    Some(index) => self.code_cell(
                                        &lines[index],
                                        h,
                                        index,
                                        numbers,
                                        partial,
                                        cx,
                                    ),
                                    None => div().flex_1().into_any_element(),
                                },
                            ))
                        } else {
                            let index = a?;
                            row.child(self.code_cell(
                                &lines[index],
                                h,
                                index,
                                [true, true],
                                partial,
                                cx,
                            ))
                        }
                    }
                })
            })
            .collect()
    }

    fn composer(&self, compact_review: bool, cx: &Context<Self>) -> AnyElement {
        let blocked = self.changes.as_ref().is_some_and(|c| c.commit_blocked());
        let disabled = self.writing || self.tree_writing || !self.summary_current || blocked;
        let staged = self.changes.as_ref().map(|c| c.files(Side::Staged).len());
        let head = self.changes.as_ref().and_then(|c| c.head());
        let mut details = div().flex_none().flex().flex_col().gap_1();
        if blocked {
            details = details.child(
                div()
                    .id("changes-operation")
                    .role(Role::Status)
                    .aria_label(message("changes_operation"))
                    .child(message("changes_operation")),
            );
        }
        let mut actions = Toolbar::new("commit-actions")
            .aria_label(message("changes_commit"))
            .flex_none()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2();
        if let Some(confirm) = &self.confirmation {
            let warning = t!(
                "changes_confirm_target",
                path = self.tree.root_path.display(),
                head = confirm.head().unwrap_or_default()
            )
            .into_owned();
            details = details.child(
                div()
                    .id("amend-warning")
                    .role(Role::Alert)
                    .aria_label(warning.clone())
                    .child(
                        gpui_kit::component::alert::Alert::warning("amend-confirmation", warning)
                            .text_color(cx.theme().foreground),
                    ),
            );
            actions = actions
                .child(
                    Button::new("confirm-amend")
                        .primary()
                        .when(compact_review, |button| button.small())
                        .label(message("changes_confirm"))
                        .disabled(disabled)
                        .on_click(cx.listener(|this, _, w, cx| this.commit(true, w, cx))),
                )
                .child(
                    Button::new("cancel-amend")
                        .when(compact_review, |button| button.small())
                        .label(message("diff_cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirmation = None;
                            cx.notify();
                        })),
                );
        } else {
            let status: SharedString = match staged {
                None => message("history_loading"),
                Some(0) => message("changes_no_staged"),
                Some(count) => t!("changes_staged_count", count = count)
                    .into_owned()
                    .into(),
            };
            let label = div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x_2()
                .when(compact_review, |label| {
                    label
                        .flex_none()
                        .flex_col()
                        .items_start()
                        .line_height(px(14.))
                })
                .child(message("changes_message"))
                .child(
                    Label::new(status)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground),
                );
            let editor = Textarea::new(&self.draft)
                .h(px(if compact_review { 30. } else { 52. }))
                .aria_label(message("changes_message"))
                .readonly(self.writing);
            details = details.child(
                div()
                    .flex()
                    .when_else(
                        compact_review,
                        |row| row.items_center().gap_2(),
                        |column| column.flex_col().gap_1(),
                    )
                    .child(label)
                    .child(
                        div()
                            .min_w_0()
                            .when(compact_review, |editor| editor.flex_1())
                            .child(editor),
                    ),
            );
            if self.changes.is_some() && head.is_none() {
                details = details.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(message("unborn")),
                );
            }
            actions = actions
                .child(
                    Button::new("commit")
                        .primary()
                        .when(compact_review, |button| button.small())
                        .label(message("changes_commit"))
                        .disabled(disabled || staged == Some(0))
                        .on_click(cx.listener(|this, _, w, cx| this.commit(false, w, cx))),
                )
                .child(
                    Button::new("amend")
                        .when(compact_review, |button| button.small())
                        .label(message("changes_amend"))
                        .disabled(disabled || head.is_none())
                        .on_click(cx.listener(|this, _, w, cx| this.commit(true, w, cx))),
                );
        }
        div()
            .flex_none()
            .flex()
            .flex_col()
            .min_h_0()
            .max_h(relative(if compact_review { 0.43 } else { 0.64 }))
            .gap_1()
            .pt_2()
            .when(compact_review, |composer| composer.pt_1())
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id("commit-details")
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(details),
            )
            .child(actions)
            .into_any_element()
    }
}

impl Drop for ChangesView {
    fn drop(&mut self) {
        cancel_read(&mut self.read);
    }
}

fn cancel_read(read: &mut Option<Arc<AtomicBool>>) {
    if let Some(flag) = read.take() {
        flag.store(true, Ordering::Relaxed);
    }
}

impl Render for ChangesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = window.viewport_size().height <= px(480.);
        let compact_review = compact && self.pick.is_some();
        let root = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .when(compact, |root| root.gap_1().p_2());
        let mut review_panel = div()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_1();
        if let Some((side, file)) = &self.pick {
            let label = format!("{} · {}", message(side_key(*side)), file_path(file.file()));
            let busy = self.writing || self.tree_writing || self.read.is_some();
            let can_apply = self
                .review
                .as_ref()
                .is_some_and(|review| review.can_apply());
            let has_text = self
                .review
                .as_ref()
                .is_some_and(|review| matches!(review.diff(), FileDiff::Text(h) if !h.is_empty()));
            let scope = self.scope.as_ref().unwrap_or(&Scope::File);
            let key = match (side, scope) {
                (Side::Unstaged, Scope::Lines(_)) => "changes_stage_line",
                (Side::Staged, Scope::Lines(_)) => "changes_unstage_line",
                (Side::Unstaged, Scope::Hunk(_)) => "changes_stage_hunk",
                (Side::Staged, Scope::Hunk(_)) => "changes_unstage_hunk",
                (Side::Unstaged, _) => "changes_stage_file",
                (Side::Staged, _) => "changes_unstage_file",
            };
            let apply_label: SharedString = match scope {
                Scope::Lines(lines) if lines.len() > 1 => t!(
                    if *side == Side::Unstaged {
                        "changes_stage_lines"
                    } else {
                        "changes_unstage_lines"
                    },
                    count = lines.len()
                )
                .into_owned()
                .into(),
                _ => message(key),
            };
            let path = file.file().path.clone();
            review_panel = review_panel.child(
                div()
                    .id("change-path")
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(label.clone())
                    .flex_none()
                    .truncate()
                    .child(label),
            );
            review_panel = review_panel.child(
                Toolbar::new("change-review-actions")
                    .aria_label(message("changes_review"))
                    .flex_none()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        self.scope_button(
                            "change-file-scope".into(),
                            message("changes_file").to_string(),
                            Scope::File,
                            cx,
                        )
                        .disabled(!can_apply || busy),
                    )
                    .child(
                        Button::new("organize-file")
                            .small()
                            .label(message("organize"))
                            .disabled(!can_apply || busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.emit(OpenOrganization {
                                    tree: this.tree.clone(),
                                    paths: [path.clone()].into(),
                                });
                            })),
                    )
                    .child(
                        Button::new("change-apply")
                            .small()
                            .primary()
                            .label(apply_label)
                            .disabled(!can_apply || busy || self.scope.is_none())
                            .on_click(cx.listener(|this, _, w, cx| this.apply(w, cx))),
                    )
                    .child(
                        Button::new("change-paired")
                            .small()
                            .label(message(if self.paired {
                                "diff_unified"
                            } else {
                                "diff_pair"
                            }))
                            .disabled(!has_text)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.paired = !this.paired;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("change-expand")
                            .small()
                            .label(message(if self.expanded {
                                "diff_restore"
                            } else {
                                "diff_expand"
                            }))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.expanded = !this.expanded;
                                cx.notify();
                            })),
                    ),
            );
        }
        let review_panel = review_panel.child(self.preview(
            self.paired && window.viewport_size().width >= px(700.),
            compact_review,
            cx,
        ));
        let progress = if self.writing {
            Some(message("changes_writing"))
        } else {
            self.read.is_some().then(|| message("diff_loading_file"))
        };
        let notice = self.notice.as_ref().map(|(key, detail)| {
            let text = if detail.is_empty() {
                message(key)
            } else {
                format!("{} · {detail}", message(key)).into()
            };
            let role = if key.contains("error") || *key == "changes_stale" {
                Role::Alert
            } else {
                Role::Status
            };
            (role, text)
        });
        root.child(review_panel)
            .when(!self.expanded, |root| {
                root.child(self.composer(compact_review, cx))
            })
            .child(panel_feedback(progress, notice))
    }
}
