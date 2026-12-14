mod selection;
mod template;

use super::{
    context_menu::{self, attach, confirm_target, copy_item, target_item},
    diff::{LinePan, describe, diff_column_advance, file_path, line_cell_with_code, paint_line},
    message,
    organization::OpenOrganization,
    panel_feedback,
    preview::{self, HorizontalPan},
};
use crate::git::{
    GitError,
    changes::{Change, Changes, Review, Scope, Side, commit_template},
    diff::{DiffLine, FileDiff, FileStatus},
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
use selection::{Point as CodePoint, Selection, Version};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use template::TemplateAction;

const PREVIEW_ROW_HEIGHT: Pixels = px(26.);

#[derive(Clone, Copy)]
enum PreviewRow {
    Hunk(usize),
    Lines(usize, Option<usize>, Option<usize>),
}

#[derive(Default)]
struct PreviewRows {
    unified: Vec<PreviewRow>,
    paired: Vec<PreviewRow>,
    max_columns: usize,
    images: [Option<preview::ImagePreview>; 2],
}

impl PreviewRows {
    fn build(review: &Review, queue: &RefreshQueue, cancel: &AtomicBool) -> Result<Self, GitError> {
        let images = review.image_previews(queue, cancel, |image| {
            preview::cached_image(image, preview::IMAGE_EDGE).ok()
        });
        let mut rows = Self {
            images,
            ..Self::default()
        };
        if let FileDiff::Text(hunks) = review.diff() {
            for (h, hunk) in hunks.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(GitError::Cancelled);
                }
                for line in &hunk.lines {
                    rows.max_columns = rows.max_columns.max(super::diff::display_columns(line));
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
    configured_template: Option<commit_template::CommitTemplate>,
    template_read: Option<Arc<AtomicBool>>,
    confirmation: Option<Arc<Changes>>,
    notice: Option<(&'static str, String)>,
    read: Option<Arc<AtomicBool>>,
    writing: bool,
    tree_writing: bool,
    paired: bool,
    source_only: bool,
    image_side: Option<usize>,
    image_zoom: [preview::image_view::ImageZoom; 2],
    after_focus: FocusHandle,
    expanded: bool,
    scroll: ListState,
    x_offset: Rc<Cell<Pixels>>,
    preview_focus: FocusHandle,
    selection: Option<Selection>,
    selecting: bool,
}

fn side_key(side: Side) -> &'static str {
    match side {
        Side::Unstaged => "changes_unstaged",
        Side::Staged => "changes_staged",
    }
}

impl EventEmitter<OpenOrganization> for ChangesView {}

impl preview::image_view::ImageViewer for ChangesView {
    fn zoom(&mut self, pane: usize) -> &mut preview::image_view::ImageZoom {
        &mut self.image_zoom[pane]
    }

    fn adjust(
        &mut self,
        action: preview::image_view::Zoom,
        size: (u32, u32),
        anchor: Option<Point<Pixels>>,
    ) {
        if let Some([before, after]) = self.different_sizes() {
            self.image_zoom[0].apply(action, before, anchor);
            self.image_zoom[1].apply(action, after, anchor);
        } else {
            self.image_zoom[0].apply(action, size, anchor);
        }
    }
}

impl ChangesView {
    pub(super) fn new(
        tree: Worktree,
        queue: RefreshQueue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        preview::observe_wrapping(cx, |this| this.scroll.remeasure());
        let draft = cx.new(|cx| TextareaState::new(window, cx));
        let mut view = Self {
            tree,
            queue,
            changes: None,
            summary_current: false,
            pick: None,
            review: None,
            rows: Default::default(),
            scope: None,
            draft,
            configured_template: None,
            template_read: None,
            confirmation: None,
            notice: None,
            read: None,
            writing: false,
            tree_writing: false,
            paired: false,
            source_only: false,
            image_side: None,
            image_zoom: Default::default(),
            after_focus: cx.focus_handle().tab_stop(true),
            expanded: false,
            scroll: preview::rows(),
            x_offset: Rc::default(),
            preview_focus: cx.focus_handle().tab_stop(true),
            selection: None,
            selecting: false,
        };
        view.template_action(TemplateAction::Load, window, cx);
        view
    }

    pub(super) fn show_summary(&mut self, cx: &mut Context<Self>) {
        cancel_read(&mut self.read);
        self.pick = None;
        self.review = None;
        self.set_preview_rows(PreviewRows::default(), cx);
        self.scope = None;
        self.selection = None;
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
            self.set_preview_rows(PreviewRows::default(), cx);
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
        let queue = self.queue.clone();
        let worker_flag = flag.clone();
        let task = cx.background_executor().spawn(async move {
            let review = file.review(&tree, side, &worker_flag)?;
            let rows = match &review {
                Some(review) => PreviewRows::build(review, &queue, &worker_flag)?,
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
                            this.selection = None;
                            this.notice = Some(("changes_stale", String::new()));
                        }
                        this.review = view.map(Arc::new);
                        this.set_preview_rows(rows, cx);
                    }
                    Err(e) => {
                        this.notice = Some(("changes_read_error", e.to_string()));
                        this.review = None;
                        this.set_preview_rows(PreviewRows::default(), cx);
                        this.scope = None;
                        this.selection = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set_preview_rows(&mut self, rows: PreviewRows, cx: &mut App) {
        if self
            .rows
            .images
            .each_ref()
            .map(|i| i.as_ref().map(|v| v.size))
            != rows.images.each_ref().map(|i| i.as_ref().map(|v| v.size))
        {
            self.image_zoom = Default::default();
            self.image_side = None;
        }
        for version in std::mem::replace(&mut self.rows, rows)
            .images
            .into_iter()
            .flatten()
        {
            if !self
                .rows
                .images
                .iter()
                .flatten()
                .any(|next| Arc::ptr_eq(&next.image, &version.image))
            {
                cx.defer(move |cx| cx.drop_image(version.image, None));
            }
        }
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
        self.source_only = false;
        self.review = None;
        self.set_preview_rows(PreviewRows::default(), cx);
        self.scroll = preview::rows();
        self.x_offset.set(px(0.));
        self.selection = None;
        self.selecting = false;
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
                            this.set_preview_rows(PreviewRows::default(), cx);
                            this.selection = None;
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

    fn confirm_discard(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.review.clone().filter(|review| review.can_discard()) else {
            return;
        };
        let scope = format!(
            "{}\n\n{}\n{}",
            message("changes_discard_effect"),
            self.tree.root_path.display(),
            file_path(review.file())
        );
        let view = cx.entity().downgrade();
        confirm_target(
            w,
            cx,
            message("changes_discard"),
            scope.into(),
            move |w, cx| {
                let _ = view.update(cx, |this, cx| {
                    if this.writing
                        || this.tree_writing
                        || this.read.is_some()
                        || this
                            .review
                            .as_ref()
                            .is_none_or(|current| !Arc::ptr_eq(current, &review))
                    {
                        this.notice = Some(("changes_stale", String::new()));
                        cx.notify();
                        return;
                    }
                    let queue = this.queue.clone();
                    this.write(
                        w,
                        cx,
                        "changes_discarded",
                        move || review.discard(&queue),
                        false,
                    );
                });
            },
        );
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
        row: (usize, usize),
        numbers: [bool; 2],
        partial: bool,
        pan: Option<LinePan>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let old_visible = numbers[0] && line.old_number.is_some();
        let new_visible = numbers[1] && line.new_number.is_some();
        let version = if new_visible {
            Version::New
        } else {
            Version::Old
        };
        let (h, i) = row;
        let cell = line_cell_with_code(Some(line), numbers, cx, |line| {
            let painted = paint_line(line, pan);
            let end = painted.start + painted.len;
            let highlighted = self
                .selection
                .filter(|selection| match selection.version {
                    Version::Old => old_visible,
                    Version::New => new_visible,
                })
                .and_then(|selection| selection.offsets(row, end))
                .map(|r| {
                    r.start.saturating_sub(painted.start)..r.end.saturating_sub(painted.start)
                });
            let selection_style = HighlightStyle {
                background_color: Some(cx.theme().accent),
                color: Some(cx.theme().accent_foreground),
                ..Default::default()
            };
            let text = StyledText::new(painted.text).with_highlights(
                highlighted
                    .filter(|r| !r.is_empty())
                    .map(|r| (r, selection_style)),
            );
            let layout = text.layout().clone();
            let position = move |point: Point<Pixels>| CodePoint {
                row,
                offset: painted.start
                    + if pan.is_none() {
                        layout
                            .index_for_position(point)
                            .unwrap_or_else(|index| index)
                            .min(painted.len)
                    } else {
                        layout.line_layout_for_index(0).map_or(0, |line| {
                            line.unwrapped_layout
                                .closest_index_for_x(point.x - layout.bounds().left())
                                .min(painted.len)
                        })
                    },
            };
            let click_position = position.clone();
            div()
                .flex()
                .items_center()
                .min_h(PREVIEW_ROW_HEIGHT)
                .cursor_text()
                .relative()
                .left(-painted.offset)
                .when(pan.is_some(), |d| d.whitespace_nowrap())
                .when(pan.is_none(), |d| {
                    d.flex_col()
                        .items_stretch()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, w, cx| {
                        let point = click_position(event.position);
                        this.selecting = true;
                        if let Some(selection) = &mut this.selection
                            && event.modifiers.shift
                            && match selection.version {
                                Version::Old => old_visible,
                                Version::New => new_visible,
                            }
                        {
                            selection.head = point;
                        } else {
                            this.selection = Some(Selection {
                                version,
                                anchor: point,
                                head: point,
                            });
                        }
                        w.focus(&this.preview_focus, cx);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    if this.selecting
                        && event.dragging()
                        && let Some(selection) = &mut this.selection
                        && match selection.version {
                            Version::Old => old_visible,
                            Version::New => new_visible,
                        }
                    {
                        let point = position(event.position);
                        if selection.head != point {
                            selection.head = point;
                            cx.notify();
                        }
                    }
                }))
                .child(text)
                .into_any_element()
        })
        .when(preview::wrapping(cx), |cell| cell.items_start().h_auto());
        let name = describe(line);
        let action = partial && (line.old_number.is_none() || line.new_number.is_none());
        let item = action
            .then(|| self.scope_menu_item(Scope::Lines([(h, i)].into()), cx))
            .flatten();
        let view = cx.entity().downgrade();
        let menu = move |mut menu: PopupMenu, _: &mut Window, cx: &mut Context<PopupMenu>| {
            if let Some(item) = &item {
                menu = menu.item(item());
            }
            if let Some(view) = view.upgrade()
                && let Some(text) = view.read(cx).copy_preview(Some((row, version)))
            {
                menu = menu.item(copy_item(message("menu_copy_text"), text));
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
                .px_0()
                .when(!preview::wrapping(cx), |d| d.h_full())
                .when(preview::wrapping(cx), |d| {
                    d.h_auto().min_h(PREVIEW_ROW_HEIGHT).py_0()
                })
                .line_height(PREVIEW_ROW_HEIGHT)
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
                .when(!preview::wrapping(cx), |d| d.h_full())
                .child(attach(button, menu))
                .into_any_element()
        } else {
            attach(
                div()
                    .id(ElementId::Name(
                        format!("context-{h}-{i}-{}", numbers[0]).into(),
                    ))
                    .role(Role::Group)
                    .flex_1()
                    .min_w_0()
                    .when(!preview::wrapping(cx), |d| d.h_full())
                    .flex()
                    .child(cell)
                    .aria_label(name),
                menu,
            )
            .into_any_element()
        }
    }

    fn copy_preview(&self, line: Option<((usize, usize), Version)>) -> Option<String> {
        let review = self.review.as_ref()?;
        let FileDiff::Text(hunks) = review.diff() else {
            return None;
        };
        let path = &review.file().path;
        if let Some(text) = self
            .selection
            .and_then(|selection| selection.clipboard(path, hunks))
        {
            return Some(text);
        }
        let (row, version) = line?;
        Selection {
            version,
            anchor: CodePoint { row, offset: 0 },
            head: CodePoint {
                row,
                offset: usize::MAX,
            },
        }
        .clipboard(path, hunks)
    }

    // Equal-sized versions share a scroll handle. Resized images need their own fit and pan bounds.
    fn different_sizes(&self) -> Option<[(u32, u32); 2]> {
        let [Some(before), Some(after)] = &self.rows.images else {
            return None;
        };
        (self.image_side.is_none() && before.size != after.size)
            .then_some([before.size, after.size])
    }

    fn image_comparison(&self, cx: &Context<Self>) -> AnyElement {
        let images = &self.rows.images;
        let both = images.iter().all(Option::is_some);
        let active = self.image_side.unwrap_or(usize::from(images[0].is_none()));
        let focus = [&self.preview_focus, &self.after_focus];
        let mut bar = Toolbar::new("compare-zoom")
            .aria_label(message("files_image_preview"))
            .flex()
            .items_center()
            .gap_1()
            .flex_wrap()
            .flex_none();
        if both {
            let images_differ =
                images[0].as_ref().map(|i| i.size) != images[1].as_ref().map(|i| i.size);
            for (side, key) in [
                (None, "image_compare"),
                (Some(0), "changes_image_before"),
                (Some(1), "changes_image_after"),
            ] {
                let selected = self.image_side == side;
                bar = bar.child(
                    Button::new(key)
                        .small()
                        .ghost()
                        .label(message(key))
                        .selected(selected)
                        .toggled(selected)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            if this.image_side != side {
                                if this.image_side.is_none() || side.is_none() || images_differ {
                                    this.image_zoom = Default::default();
                                }
                                this.image_side = side;
                            }
                            w.focus(
                                if side == Some(1) {
                                    &this.after_focus
                                } else {
                                    &this.preview_focus
                                },
                                cx,
                            );
                            cx.notify();
                        })),
                );
            }
            bar = bar.child(div().flex_1());
        }
        let different = self.different_sizes().is_some();
        let size = images[active].as_ref().unwrap().size;
        bar = self.image_zoom[0].controls(bar, !different, size, focus[active], cx);
        let mut panes = div().flex().flex_1().gap_2().min_w_0().min_h_0();
        for (i, key) in ["changes_image_before", "changes_image_after"]
            .into_iter()
            .enumerate()
        {
            if self.image_side.is_some_and(|side| side != i) {
                continue;
            }
            let Some(version) = &images[i] else {
                let absent = self.review.as_ref().is_some_and(|review| {
                    matches!(
                        (i, review.file().status),
                        (0, FileStatus::Added) | (1, FileStatus::Deleted)
                    )
                });
                let reason = message(if absent {
                    "changes_image_absent"
                } else {
                    "changes_image_unavailable"
                });
                bar = bar.child(
                    Label::new(format!("{} · {reason}", message(key)))
                        .text_sm()
                        .truncate(),
                );
                continue;
            };
            let mut label = format!(
                "{} · {} × {} px",
                message(key),
                version.size.0,
                version.size.1
            );
            let pane = if different { i } else { 0 };
            let zoom = &self.image_zoom[pane];
            if different {
                let scale = zoom
                    .percent()
                    .map_or_else(|| message("files_zoom_fit"), |p| format!("{p:.0}%").into());
                label.push_str(&format!(" · {scale}"));
            }
            let viewport = zoom.viewport(
                &version.image,
                version.size,
                pane,
                label.clone().into(),
                focus[i],
                cx,
            );
            panes = panes.child(
                div()
                    .id(("compare-image", i))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted)
                    .overflow_hidden()
                    .child(
                        div()
                            .px_2()
                            .pt_1()
                            .child(Label::new(label).text_sm().truncate()),
                    )
                    .child(viewport),
            );
        }
        div()
            .id("change-image-preview")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_1()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.expanded {
                    this.expanded = false;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(panes)
            .child(bar)
            .into_any_element()
    }

    fn preview(&self, paired: bool, compact: bool, cx: &Context<Self>) -> AnyElement {
        if !self.source_only && self.rows.images.iter().any(Option::is_some) {
            return self.image_comparison(cx);
        }
        let count = self.rows.get(paired).len();
        if self.scroll.item_count() != count {
            self.scroll
                .reset_with_uniform_height(count, PREVIEW_ROW_HEIGHT);
        }
        let advance = diff_column_advance(cx);
        let pan = (!preview::wrapping(cx)).then(|| {
            HorizontalPan::new(
                &self.scroll,
                &self.x_offset,
                advance * self.rows.max_columns as f32,
                px(if paired { 70. } else { 122. }),
                paired,
            )
        });
        let row_pan = pan.clone();
        let key_pan = pan.clone();
        let panel = div()
            .id("changes-preview")
            .flex_1()
            .when(!self.expanded, |panel| {
                panel.flex_initial().when(count != 0, |panel| {
                    let rows = if preview::wrapping(cx) {
                        count.max(8)
                    } else {
                        count
                    };
                    panel.h(PREVIEW_ROW_HEIGHT * rows + px(if compact { 2. } else { 10. }))
                })
            })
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
                    .when_some(pan.clone(), |panel, pan| {
                        panel.on_scroll(move |event, w, cx| pan.wheel(event, w, cx))
                    })
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.selecting = false),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.selecting = false),
                    )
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
                let top = this.scroll.logical_scroll_top().item_ix;
                let page = this.scroll.viewport_bounds().size.height;
                if e.keystroke.key == "c"
                    && e.keystroke.modifiers.secondary(cx)
                    && let Some(text) = this.copy_preview(None)
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    cx.stop_propagation();
                    return;
                }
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
                    let row = this
                        .rows
                        .get(paired)
                        .iter()
                        .skip(top)
                        .find_map(|row| match *row {
                            PreviewRow::Lines(h, a, b) => Some((h, a, b)),
                            PreviewRow::Hunk(_) => None,
                        });
                    let copy = row.and_then(|(h, a, b)| {
                        let review = this.review.as_ref()?;
                        let FileDiff::Text(hunks) = review.diff() else {
                            return None;
                        };
                        let i = b.or(a)?;
                        let version =
                            if (paired && b.is_none()) || hunks[h].lines[i].new_number.is_none() {
                                Version::Old
                            } else {
                                Version::New
                            };
                        this.copy_preview(Some(((h, i), version)))
                    });
                    let item = this.scope_menu_item(scope, cx);
                    if item.is_some() || copy.is_some() {
                        let anchor = preview::menu_anchor(&this.scroll, top);
                        cx.stop_propagation();
                        context_menu::show(w, cx, anchor, move |mut menu, _, _| {
                            if let Some(item) = item {
                                menu = menu.item(item());
                            }
                            if let Some(text) = copy {
                                menu = menu.item(copy_item(message("menu_copy_text"), text));
                            }
                            menu
                        });
                    }
                    return;
                }
                match e.keystroke.key.as_str() {
                    "up" => this.scroll.scroll_by(-PREVIEW_ROW_HEIGHT),
                    "down" => this.scroll.scroll_by(PREVIEW_ROW_HEIGHT),
                    "pageup" => this.scroll.scroll_by(-page),
                    "pagedown" => this.scroll.scroll_by(page),
                    "home" => this.scroll.scroll_to(ListOffset::default()),
                    "end" => this.scroll.scroll_to_end(),
                    "left" | "right" if key_pan.is_some() => {
                        let delta = if e.keystroke.key == "left" {
                            -px(64.)
                        } else {
                            px(64.)
                        };
                        key_pan.as_ref().unwrap().move_by(delta, w);
                    }
                    _ => return,
                }
                cx.notify();
                cx.stop_propagation();
            }))
            .child(
                list(
                    self.scroll.clone(),
                    cx.processor(move |this, index, _, cx| {
                        this.preview_row(paired, index, row_pan.as_ref(), advance, cx)
                            .map(IntoElement::into_any_element)
                            .unwrap_or_else(|| Empty.into_any_element())
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
            .vertical_scrollbar(&self.scroll)
            .when_some(pan, |d, pan| d.horizontal_scrollbar(&pan))
            .into_any_element()
    }

    fn preview_row(
        &self,
        paired: bool,
        i: usize,
        horizontal: Option<&HorizontalPan>,
        advance: Pixels,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let review = self.review.as_ref()?;
        let FileDiff::Text(hunks) = review.diff() else {
            return None;
        };
        let partial = review.partial();
        let pan = horizontal.map(|horizontal| {
            let offset = horizontal.position();
            LinePan {
                offset: (offset > px(0.)).then_some(offset),
                advance,
            }
        });
        let row = div()
            .id(("change-diff-row", i))
            .role(Role::Row)
            .aria_row_index(i)
            .flex()
            .items_center()
            .min_h(PREVIEW_ROW_HEIGHT)
            .when(!preview::wrapping(cx), |row| row.h(PREVIEW_ROW_HEIGHT))
            .when_some(horizontal.cloned(), |row, pan| {
                row.on_scroll(move |e, w, cx| pan.wheel(e, w, cx))
            })
            .line_height(PREVIEW_ROW_HEIGHT)
            .text_size(px(13.))
            .font_family(cx.theme().mono_font_family.clone())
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
                            Some(index) => {
                                self.code_cell(&lines[index], (h, index), numbers, partial, pan, cx)
                            }
                            None => div().flex_1().into_any_element(),
                        },
                    ))
                } else {
                    let index = a?;
                    row.child(self.code_cell(
                        &lines[index],
                        (h, index),
                        [true, true],
                        partial,
                        pan,
                        cx,
                    ))
                }
            }
        })
    }

    fn composer(&self, compact_review: bool, cx: &Context<Self>) -> AnyElement {
        let blocked = self.changes.as_ref().is_some_and(|c| c.commit_blocked());
        let disabled = self.writing || self.tree_writing || !self.summary_current || blocked;
        let staged = self.changes.as_ref().map(|c| c.files(Side::Staged).len());
        let head = self.changes.as_ref().and_then(|c| c.head());
        let mut details = div().flex_1().min_h_0().flex().flex_col().gap_1();
        if blocked {
            details = details.child(
                div()
                    .id("changes-operation")
                    .flex_none()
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
                    .flex_none()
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
        actions = actions.child(self.template_button(compact_review, cx));
        let status: SharedString = match staged {
            None => message("history_loading"),
            Some(0) => message("changes_no_staged"),
            Some(count) => t!("changes_staged_count", count = count)
                .into_owned()
                .into(),
        };
        let label = div()
            .flex_none()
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
            .h(relative(1.))
            .aria_label(message("changes_message"))
            .readonly(self.writing);
        details = details.child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .when_else(
                    compact_review,
                    |row| row.items_center().gap_2(),
                    |column| column.flex_col().gap_1(),
                )
                .child(label)
                .child(div().h_full().min_h_0().min_w_0().flex_1().child(editor)),
        );
        if self.changes.is_some() && head.is_none() {
            details = details.child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(message("unborn")),
            );
        }
        div()
            .flex_1()
            .flex()
            .flex_col()
            .min_h_0()
            .gap_1()
            .pt_2()
            .when(compact_review, |composer| composer.pt_1())
            .border_t_1()
            .border_color(cx.theme().border)
            .child(details)
            .child(actions)
            .into_any_element()
    }
}

impl Drop for ChangesView {
    fn drop(&mut self) {
        cancel_read(&mut self.read);
        cancel_read(&mut self.template_read);
    }
}

fn cancel_read(read: &mut Option<Arc<AtomicBool>>) {
    if let Some(flag) = read.take() {
        flag.store(true, Ordering::Relaxed);
    }
}

impl Render for ChangesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.source_only && self.different_sizes().is_some() {
            preview::image_view::ImageZoom::sync_pan(&mut self.image_zoom);
        }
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
            .when(!self.expanded, |panel| {
                let height = if self.confirmation.is_some() {
                    0.38
                } else {
                    0.54
                };
                if !self.source_only && self.rows.images.iter().any(Option::is_some) {
                    panel.flex_none().h(relative(height))
                } else {
                    panel.flex_none().max_h(relative(height))
                }
            })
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
            let can_discard = self
                .review
                .as_ref()
                .is_some_and(|review| review.can_discard());
            let has_text = self
                .review
                .as_ref()
                .is_some_and(|review| matches!(review.diff(), FileDiff::Text(h) if !h.is_empty()));
            let has_images = self.rows.images.iter().any(Option::is_some);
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
                    .when(*side == Side::Unstaged, |bar| {
                        bar.child(
                            Button::new("change-discard")
                                .small()
                                .label(message("changes_discard"))
                                .disabled(!can_discard || busy)
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.confirm_discard(w, cx)),
                                ),
                        )
                    })
                    .when(has_images && has_text, |bar| {
                        bar.child(
                            Button::new("change-toggle-image")
                                .small()
                                .label(message(if self.source_only {
                                    "preview_view_image"
                                } else {
                                    "preview_view_source"
                                }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.source_only = !this.source_only;
                                    if !this.source_only {
                                        this.scope = Some(Scope::File);
                                        this.selection = None;
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .when(has_text && (!has_images || self.source_only), |bar| {
                        bar.child(
                            Button::new("change-paired")
                                .small()
                                .label(message(if self.paired {
                                    "diff_unified"
                                } else {
                                    "diff_pair"
                                }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.paired = !this.paired;
                                    this.scroll.reset(0);
                                    cx.notify();
                                })),
                        )
                    })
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
            .when(progress.is_some() || notice.is_some(), |root| {
                root.child(panel_feedback(progress, notice))
            })
    }
}
