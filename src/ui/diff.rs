#[path = "file_history.rs"]
mod file_history;
pub(super) mod syntax;

use std::{
    cell::Cell,
    ffi::{OsStr, OsString},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui_kit::{
    base::{
        Toolbar,
        actions::{Cancel, Confirm},
    },
    component::{
        ActiveTheme, Disableable, Selectable, Sizable, WindowExt,
        alert::Alert,
        button::{Button, ButtonVariants},
        dialog::DialogClose,
        empty::Empty as EmptyState,
        input::{Editor, EditorState, Input, InputEvent, InputState},
        label::Label,
        list::ListItem,
        menu::PopupMenu,
        resizable::{HandleEdge, resize_handle},
        scroll::ScrollableElement,
        separator::Separator,
    },
    prelude::*,
    *,
};
use rust_i18n::t;

use super::context_menu::{self, attach, copy_item, target_item};
use super::{
    LatestGitRead, message, panel_feedback,
    preview::{self, HorizontalPan},
};
use crate::git::{
    GitError,
    diff::{Comparison, DiffLine, Endpoint, FileChange, FileDiff, FileStatus, Hunk},
    history::range_diff::{PairStatus, RangeDiff, SeriesCommit},
    repository::Worktree,
};

const FILE_ROW_HEIGHT: Pixels = px(28.);
const NARROW_DIFF_WIDTH: Pixels = px(960.);
pub(super) const LONG_LINE_BYTES: usize = 16 * 1024;
const PAINT_LINE_BYTES: usize = 4 * 1024;

const RANGE_ENDPOINTS: [&str; 4] = [
    "range_diff_old_base",
    "range_diff_old_tip",
    "range_diff_new_base",
    "range_diff_new_tip",
];
const RANGE_DIFF_ROW_HEIGHT: Pixels = px(48.);
const STACKED_RANGE_DIFF_WIDTH: Pixels = px(620.);

pub(super) struct OpenRangeDiffCommit(pub String);

pub(super) struct RangeDiffView {
    tree: Worktree,
    inputs: [Entity<InputState>; 4],
    result: Option<Arc<RangeDiff>>,
    request: LatestGitRead,
    error: Option<String>,
    selected: usize,
    compare_focus: FocusHandle,
    rows_focus: FocusHandle,
    rows_scroll: UniformListScrollHandle,
}

impl EventEmitter<OpenRangeDiffCommit> for RangeDiffView {}

impl RangeDiffView {
    pub(super) fn new(tree: Worktree, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let inputs = std::array::from_fn(|_| {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder(message("diff_reference")));
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.compare(window, cx);
                }
            })
            .detach();
            input
        });
        Self {
            tree,
            inputs,
            result: None,
            request: LatestGitRead::default(),
            error: None,
            selected: 0,
            compare_focus: cx.focus_handle(),
            rows_focus: cx.focus_handle().tab_stop(true),
            rows_scroll: UniformListScrollHandle::new(),
        }
    }

    pub(super) fn open(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let state = view.read(cx);
        let focus = if state.result.is_some() {
            state.rows_focus.clone()
        } else {
            state.inputs[0].read(cx).focus_handle(cx)
        };
        window.open_dialog(cx, move |dialog, window, cx| {
            let closing = view.clone();
            let comparing = view.clone();
            dialog
                .title(message("range_diff"))
                .width(px(704.))
                .close_button(false)
                .overlay_closable(false)
                .on_ok(move |_, window, cx| {
                    if comparing.read(cx).compare_focus.is_focused(window) {
                        comparing.update(cx, |this, cx| this.compare(window, cx));
                    }
                    false
                })
                .on_close(move |_, _, cx| {
                    closing.update(cx, Self::cancel);
                })
                .child(view.clone())
                .footer(view.read(cx).footer(&view, window))
        });
        window.on_next_frame(move |window, cx| {
            if window.has_active_dialog(cx) {
                window.focus(&focus, cx);
            }
        });
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.request.cancel();
        cx.notify();
    }

    fn compare(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.request.pending() {
            return;
        }
        let revisions = self
            .inputs
            .each_ref()
            .map(|input| input.read(cx).value().trim().to_owned());
        if let Some(index) = revisions.iter().position(String::is_empty) {
            self.error = Some(
                t!(
                    "range_diff_missing_value",
                    endpoint = message(RANGE_ENDPOINTS[index])
                )
                .into_owned(),
            );
            cx.notify();
            return;
        }
        self.error = None;
        self.result = None;
        let tree = self.tree.clone();
        let request = self.request.start();
        let flag = request.clone();
        let job = cx.background_executor().spawn(async move {
            RangeDiff::compare(&tree, revisions.each_ref().map(OsStr::new), &flag)
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |this, window, cx| {
                if !this.request.finish(&request) {
                    return;
                }
                match result {
                    Ok(result) => {
                        for (input, id) in this.inputs.iter().zip(result.endpoints()) {
                            input.update(cx, |state, cx| state.set_value(id, window, cx));
                        }
                        this.selected = 0;
                        this.rows_scroll = UniformListScrollHandle::new();
                        let focus = this.rows_focus.clone();
                        if !result.pairs().is_empty() {
                            window.on_next_frame(move |window, cx| window.focus(&focus, cx));
                        }
                        this.result = Some(Arc::new(result));
                    }
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn results(
        &self,
        result: &Arc<RangeDiff>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let pairs = result.pairs();
        let count = pairs.len();
        let [old, new] = result.omitted_merges();
        let announcement: SharedString = t!("range_diff_count", count = count).into_owned().into();
        let results = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("range-diff-status")
                    .role(Role::Status)
                    .aria_label(announcement.clone())
                    .font_weight(FontWeight::MEDIUM)
                    .child(announcement),
            )
            .when(old != 0 || new != 0, |results| {
                let notice: SharedString = t!("range_diff_omitted_merges", old = old, new = new)
                    .into_owned()
                    .into();
                results.child(
                    div()
                        .id("range-diff-merges")
                        .role(Role::Status)
                        .aria_label(notice.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(notice),
                )
            });
        if pairs.is_empty() {
            return results;
        }
        let rows = uniform_list(
            "range-diff-rows",
            count,
            cx.processor(|this, range: Range<usize>, _, cx| {
                let Some(result) = &this.result else {
                    return Vec::new();
                };
                range
                    .filter_map(|index| {
                        let pair = result.pairs().get(index)?;
                        let status = range_pair_status(pair.status);
                        let short = |commit: Option<&SeriesCommit>| {
                            commit.map_or_else(
                                || "–".into(),
                                |commit| format!("{}: {}", commit.ordinal, &commit.id[..9]),
                            )
                        };
                        let label = format!(
                            "{} · {} · {} → {}",
                            status,
                            pair.subject,
                            pair.old.as_ref().map_or("–", |commit| &commit.id),
                            pair.new.as_ref().map_or("–", |commit| &commit.id)
                        );
                        Some(
                            ListItem::new(("range-diff-row", index))
                                .role(Role::ListBoxOption)
                                .aria_selected(this.selected == index)
                                .when(this.selected == index, |row| row.aria_active_descendant())
                                .accessibility_label(label)
                                .selected(this.selected == index)
                                .h(RANGE_DIFF_ROW_HEIGHT)
                                .w_full()
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .child(format!("{status} · {}", pair.subject)),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!(
                                                    "{} → {}",
                                                    short(pair.old.as_ref()),
                                                    short(pair.new.as_ref()),
                                                )),
                                        ),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.selected = index;
                                    window.focus(&this.rows_focus, cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.rows_scroll)
        .size_full();
        let viewport = window.viewport_size();
        // The viewport also has to fit the dialog frame, endpoint form,
        // result summary, and the fixed action bar.
        let mut reserved = px(400.);
        if viewport.width < STACKED_RANGE_DIFF_WIDTH {
            reserved += px(156.);
        }
        if old != 0 || new != 0 {
            reserved += px(28.);
        }
        let page = ((f32::from(viewport.height - reserved) / f32::from(RANGE_DIFF_ROW_HEIGHT))
            as usize)
            .clamp(1, 10);
        let height = RANGE_DIFF_ROW_HEIGHT * count.clamp(1, page) as f32;
        results.child(
            div()
                .id("range-diff-results")
                .role(Role::ListBox)
                .aria_label(message("range_diff_results"))
                .track_focus(&self.rows_focus)
                .relative()
                .h(height + px(2.))
                .border_1()
                .border_color(cx.theme().border)
                .focus_visible(|style| style.border_color(cx.theme().ring))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                    let Some(result) = &this.result else {
                        return;
                    };
                    let count = result.pairs().len();
                    let next = match event.keystroke.key.as_str() {
                        "up" => this.selected.saturating_sub(1),
                        "down" => this.selected + 1,
                        "pageup" => this.selected.saturating_sub(page),
                        "pagedown" => this.selected + page,
                        "home" => 0,
                        "end" => count.saturating_sub(1),
                        _ => return,
                    };
                    this.selected = next.min(count.saturating_sub(1));
                    this.rows_scroll
                        .scroll_to_item(this.selected, ScrollStrategy::Nearest);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(rows)
                .vertical_scrollbar(&self.rows_scroll),
        )
    }

    fn footer(&self, view: &Entity<Self>, window: &Window) -> impl IntoElement {
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2();
        let Some(result) = self.result.as_ref() else {
            return actions.child(range_diff_close());
        };
        let Some(pair) = result.pairs().get(self.selected) else {
            return actions.child(range_diff_close());
        };
        for (key, commit) in [
            ("range_diff_open_old", &pair.old),
            ("range_diff_open_new", &pair.new),
        ] {
            if let Some(commit) = commit {
                let id = commit.id.clone();
                actions = actions.child(Self::result_button(
                    Button::new(key)
                        .label(message(key))
                        .tooltip(id.clone())
                        .accessibility_label(format!("{} · {id}", message(key))),
                    move |this, window, cx| {
                        this.cancel(cx);
                        window.close_dialog(cx);
                        cx.emit(OpenRangeDiffCommit(id.clone()));
                    },
                    view,
                    window,
                ));
            }
        }
        if pair.status == PairStatus::Modified {
            let result = result.clone();
            let selected = self.selected;
            actions = actions.child(Self::result_button(
                Button::new("range-diff-show-patch")
                    .primary()
                    .label(message("range_diff_patch")),
                move |_, window, cx| {
                    RangeDiffPatch::open(result.clone(), selected, window, cx);
                },
                view,
                window,
            ));
        }
        actions.child(range_diff_close())
    }

    fn result_button(
        button: Button,
        activate: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
        view: &Entity<Self>,
        window: &Window,
    ) -> Button {
        // The dialog binds Enter to Confirm before Button can turn it into a click.
        let confirm = activate.clone();
        button
            .on_action(
                window.listener_for(view, move |this, _: &Confirm, window, cx| {
                    confirm(this, window, cx)
                }),
            )
            .on_click(
                window.listener_for(view, move |this, _, window, cx| activate(this, window, cx)),
            )
    }
}

impl Render for RangeDiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let path = dunce::simplified(&self.tree.root_path)
            .display()
            .to_string();
        let pending = self.request.pending();
        let stacked = window.viewport_size().width < STACKED_RANGE_DIFF_WIDTH;
        let endpoints = self
            .inputs
            .as_chunks::<2>()
            .0
            .iter()
            .zip(RANGE_ENDPOINTS.as_chunks::<2>().0);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .text_sm()
            .child(Label::new(path).text_color(cx.theme().muted_foreground))
            .child(
                div()
                    .flex()
                    .when(stacked, |row| row.flex_col())
                    .gap_3()
                    .children(endpoints.map(|(inputs, keys)| {
                        div()
                            .flex()
                            .flex_1()
                            .flex_col()
                            .min_w_0()
                            .gap_2()
                            .p_3()
                            .bg(cx.theme().muted)
                            .children(inputs.iter().zip(keys).map(|(input, &key)| {
                                let label = message(key);
                                div()
                                    .id(key)
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(Label::new(label.clone()))
                                    .child(Input::new(input).aria_label(label).readonly(pending))
                            }))
                    })),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("range-diff-compare")
                            .primary()
                            .label(message("diff_compare"))
                            .track_focus(&self.compare_focus)
                            .on_click(cx.listener(|this, _, window, cx| this.compare(window, cx))),
                    )
                    .when(pending, |row| {
                        row.child(panel_feedback(Some(message("range_diff_loading")), None))
                    }),
            )
            .when_some(self.error.as_ref(), |body, error| {
                body.child(
                    Alert::error("range-diff-error", error.clone())
                        .title(message("range_diff_error")),
                )
            })
            .when_some(self.result.as_ref(), |body, result| {
                body.child(self.results(result, window, cx))
            })
    }
}

fn range_pair_status(status: PairStatus) -> SharedString {
    message(match status {
        PairStatus::Unchanged => "range_diff_unchanged",
        PairStatus::Modified => "range_diff_modified",
        PairStatus::OldOnly => "range_diff_old_only",
        PairStatus::NewOnly => "range_diff_new_only",
    })
}

fn range_diff_close() -> impl IntoElement {
    div()
        .flex()
        .justify_end()
        .child(div().child(DialogClose::new().trigger(|button| {
            button
                .label(message("files_close"))
                .on_action(|_: &Confirm, window, cx| window.dispatch_action(Box::new(Cancel), cx))
        })))
}

struct RangeDiffPatch {
    request: LatestGitRead,
    body: Option<Result<Entity<EditorState>, String>>,
}

impl RangeDiffPatch {
    fn open(result: Arc<RangeDiff>, index: usize, window: &mut Window, cx: &mut App) {
        let subject = result.pairs()[index].subject.clone();
        let detail = cx.new(|cx| {
            let mut request = LatestGitRead::default();
            let current = request.start();
            let flag = current.clone();
            let job = cx
                .background_executor()
                .spawn(async move { result.patch(index, &flag) });
            cx.spawn_in(window, async move |view: WeakEntity<Self>, cx| {
                let result = job.await;
                let _ = view.update_in(cx, |this, window, cx| {
                    if this.request.finish(&current) {
                        this.body = Some(
                            result
                                .map(|patch| {
                                    cx.new(|cx| {
                                        let mut editor =
                                            preview::editor(window, cx).language("diff");
                                        editor.set_value(&patch, window, cx);
                                        editor
                                    })
                                })
                                .map_err(|error| error.to_string()),
                        );
                        cx.notify();
                    }
                });
            })
            .detach();
            Self {
                request,
                body: None,
            }
        });
        window.open_dialog(cx, move |dialog, _, _| {
            let closing = detail.clone();
            dialog
                .title(message("range_diff_patch"))
                .width(px(704.))
                .close_button(false)
                .on_close(move |_, _, cx| {
                    closing.update(cx, |this, _| this.request.cancel());
                })
                .child(Label::new(subject.clone()))
                .child(detail.clone())
                .footer(range_diff_close())
        });
    }
}

impl Render for RangeDiffPatch {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        match self.body.as_ref() {
            Some(Ok(editor)) => Editor::new(editor)
                .readonly(true)
                .h((window.viewport_size().height * 0.55).min(px(420.)))
                .aria_label(message("range_diff_patch"))
                .into_any_element(),
            Some(Err(error)) => Alert::error("range-diff-patch-error", error.clone())
                .title(message("range_diff_error"))
                .into_any_element(),
            None => panel_feedback(Some(message("range_diff_loading")), None).into_any_element(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum DiffEvent {
    Expanded(bool),
    Swapped,
    ExitComparison,
    EditedEndpoints,
    OpenCommit(String),
}

#[derive(Clone, PartialEq)]
enum Request {
    Commit(OsString),
    Pair(Endpoint, Endpoint),
}

impl Request {
    fn resolve(
        &self,
        tree: &Worktree,
        reversed: bool,
        cancel: &AtomicBool,
    ) -> Result<Comparison, GitError> {
        let mut comparison = match self {
            Self::Commit(id) => Comparison::for_commit(tree, id, cancel),
            Self::Pair(a, b) => Comparison::between(tree, a.clone(), b.clone(), cancel),
        }?;
        if reversed {
            comparison.swap();
        }
        Ok(comparison)
    }
}

// Each layout refers to the same source lines. Only visible rows turn bytes into display text.
#[derive(Clone, Copy)]
enum Row {
    Hunk(usize),
    Lines(Option<usize>, Option<usize>),
}

#[derive(Default)]
struct Document {
    headers: Vec<String>,
    lines: Vec<DiffLine>,
    hunk_starts: Vec<usize>,
    unified: Vec<Row>,
    paired: Vec<Row>,
    max_columns: usize,
}

impl Document {
    fn row_text(&self, row: Row) -> String {
        match row {
            Row::Hunk(index) => self.headers[index].clone(),
            Row::Lines(first, second) => first
                .into_iter()
                .chain(second.filter(|second| Some(*second) != first))
                .map(|index| String::from_utf8_lossy(&self.lines[index].content))
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    fn build(hunks: Vec<Hunk>, cancel: &AtomicBool) -> Result<Self, GitError> {
        let mut doc = Self::default();
        for hunk in hunks {
            if cancel.load(Ordering::Relaxed) {
                return Err(GitError::Cancelled);
            }
            let header = Row::Hunk(doc.headers.len());
            doc.unified.push(header);
            doc.paired.push(header);
            let start = doc.lines.len();
            if !hunk.lines.is_empty() {
                doc.hunk_starts.push(start);
            }
            for (old, new) in hunk.paired_indices() {
                doc.paired
                    .push(Row::Lines(old.map(|i| start + i), new.map(|i| start + i)));
            }
            doc.headers.push(hunk.header);
            for line in hunk.lines {
                if cancel.load(Ordering::Relaxed) {
                    return Err(GitError::Cancelled);
                }
                let i = doc.lines.len();
                doc.max_columns = doc.max_columns.max(display_columns(&line));
                doc.unified.push(Row::Lines(
                    line.old_number.map(|_| i),
                    line.new_number.map(|_| i),
                ));
                doc.lines.push(line);
            }
        }
        Ok(doc)
    }

    fn rows(&self, paired: bool) -> &[Row] {
        if paired { &self.paired } else { &self.unified }
    }

    fn row_in_layout(&self, top: usize, from_pair: bool) -> Option<usize> {
        let anchor = self.rows(from_pair).get(top)?;
        self.rows(!from_pair)
            .iter()
            .position(|r| match (anchor, r) {
                (Row::Hunk(a), Row::Hunk(b)) => a == b,
                (Row::Lines(a, b), Row::Lines(x, y)) => {
                    (a.is_some() && (a == x || a == y)) || (b.is_some() && (b == x || b == y))
                }
                _ => false,
            })
    }
}

enum Body {
    PickCommit,
    LoadingFiles,
    Empty,
    LoadingFile,
    Error(String),
    Binary,
    Conflict,
    Text(Arc<Document>, Option<syntax::FileHighlights>),
}

enum Refresh {
    Idle,
    Loading(Option<usize>),
    Failed(Option<usize>, String),
}

impl Refresh {
    fn target(&self) -> Option<usize> {
        match self {
            Self::Loading(target) | Self::Failed(target, _) => *target,
            Self::Idle => None,
        }
    }

    fn can_select_file(&self) -> bool {
        !matches!(self, Self::Loading(None) | Self::Failed(None, _))
    }
}

fn read_file(
    comparison: &Comparison,
    file: &FileChange,
    cancel: &AtomicBool,
) -> Result<Body, GitError> {
    Ok(match comparison.file_diff(file, cancel)? {
        FileDiff::Text(hunks) => Body::Text(Arc::new(Document::build(hunks, cancel)?), None),
        FileDiff::Binary => Body::Binary,
        FileDiff::Conflict => Body::Conflict,
    })
}

fn read_refresh(
    comparison: &Comparison,
    keep: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<(Vec<FileChange>, Option<usize>, Body), GitError> {
    let files = comparison.files(cancel)?;
    let selected = files
        .iter()
        .position(|file| Some(file.path.as_path()) == keep)
        .or_else(|| (!files.is_empty()).then_some(0));
    let body = match selected {
        Some(index) => read_file(comparison, &files[index], cancel)?,
        None => Body::Empty,
    };
    Ok((files, selected, body))
}

fn literal(value: &OsStr) -> String {
    match value.to_str() {
        Some(text) if !text.chars().any(char::is_control) => text.to_owned(),
        _ => format!("{value:?}"),
    }
}

fn endpoint_name(value: &Endpoint, short: bool) -> String {
    match value {
        Endpoint::Index => message("diff_index").to_string(),
        Endpoint::Worktree => message("diff_worktree").to_string(),
        Endpoint::Revision(id) => {
            let text = literal(id);
            if short && matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return text[..9].to_owned();
            }
            if short && text.chars().count() > 30 {
                let start: String = text.chars().take(12).collect();
                let end: String = text
                    .chars()
                    .rev()
                    .take(15)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                return format!("{start}…{end}");
            }
            text
        }
    }
}

pub(super) fn file_path(file: &FileChange) -> String {
    let path = literal(file.path.as_os_str());
    match &file.old_path {
        Some(old) => format!("{} → {path}", literal(old.as_os_str())),
        None => path,
    }
}

pub(super) fn file_status(status: FileStatus) -> (&'static str, &'static str) {
    match status {
        FileStatus::Added => ("+", "diff_added"),
        FileStatus::Deleted => ("−", "diff_deleted"),
        FileStatus::Modified => ("M", "diff_modified"),
        FileStatus::Renamed => ("R", "diff_renamed"),
        FileStatus::Copied => ("C", "diff_copied"),
        FileStatus::TypeChanged => ("T", "diff_type"),
        FileStatus::Unmerged => ("!", "diff_conflict"),
    }
}

struct EndpointEditor {
    base: bool,
    input: Entity<InputState>,
}

#[derive(Clone)]
struct FileDivider;

pub(super) struct DiffView {
    tree: Worktree,
    inspection: Option<file_history::Inspection>,
    inspect_focus: FocusHandle,
    request: Option<Request>,
    pending_endpoint_edit: bool,
    reversed: bool,
    comparison: Option<Comparison>,
    files: Vec<FileChange>,
    selected: Option<usize>,
    cursor: usize,
    body: Body,
    refresh: Refresh,
    cancel: Arc<AtomicBool>,
    paired: bool,
    fits_pair: bool,
    expanded: bool,
    files_open: bool,
    file_width: Pixels,
    editor: Option<EndpointEditor>,
    file_focus: FocusHandle,
    file_toggle: FocusHandle,
    review_focus: FocusHandle,
    expand_focus: FocusHandle,
    endpoint_focus: [FocusHandle; 2],
    files_scroll: UniformListScrollHandle,
    row_scroll: ListState,
    x_offset: Rc<Cell<Pixels>>,
}

impl EventEmitter<DiffEvent> for DiffView {}

impl Drop for DiffView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl DiffView {
    pub(super) fn new(tree: Worktree, cx: &mut Context<Self>) -> Self {
        preview::observe_wrapping(cx, |this| this.row_scroll.remeasure());
        Self {
            tree,
            inspection: None,
            inspect_focus: cx.focus_handle(),
            request: None,
            pending_endpoint_edit: false,
            reversed: false,
            comparison: None,
            files: Vec::new(),
            selected: None,
            cursor: 0,
            body: Body::PickCommit,
            refresh: Refresh::Idle,
            cancel: Arc::default(),
            paired: true,
            fits_pair: false,
            expanded: false,
            files_open: false,
            file_width: px(224.),
            editor: None,
            file_focus: cx.focus_handle().tab_stop(true),
            file_toggle: cx.focus_handle(),
            review_focus: cx.focus_handle().tab_stop(true),
            expand_focus: cx.focus_handle(),
            endpoint_focus: [cx.focus_handle(), cx.focus_handle()],
            files_scroll: UniformListScrollHandle::new(),
            row_scroll: preview::rows(),
            x_offset: Rc::default(),
        }
    }

    pub(super) fn set_commits(
        &mut self,
        first: &str,
        second: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let request = match second {
            None => Request::Commit(first.into()),
            Some(second) => Request::Pair(
                Endpoint::Revision(first.into()),
                Endpoint::Revision(second.into()),
            ),
        };
        self.set_request(request, false, cx);
    }

    pub(super) fn set_endpoints(
        &mut self,
        base: Endpoint,
        target: Endpoint,
        cx: &mut Context<Self>,
    ) {
        self.set_request(Request::Pair(base, target), true, cx);
    }

    fn set_request(&mut self, request: Request, edited: bool, cx: &mut Context<Self>) {
        if self.request.as_ref() == Some(&request) && !self.reversed {
            return;
        }
        // The history view may echo a swap after updating its two selected rows.
        if self.reversed
            && let Request::Pair(a, b) = &request
            && self
                .sides()
                .as_ref()
                .is_some_and(|(left, right)| left == a && right == b)
        {
            self.request = Some(request);
            self.reversed = false;
            return;
        }
        self.request = Some(request);
        self.pending_endpoint_edit = edited;
        self.reversed = false;
        self.editor = None;
        self.load(None, None, cx);
    }

    pub(super) fn clear(&mut self, cx: &mut Context<Self>) {
        self.inspection = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.request = None;
        self.pending_endpoint_edit = false;
        self.comparison = None;
        self.selected = None;
        self.files.clear();
        self.body = Body::PickCommit;
        self.refresh = Refresh::Idle;
        self.editor = None;
        self.files_open = false;
        if self.expanded {
            self.expanded = false;
            cx.emit(DiffEvent::Expanded(false));
        }
        cx.notify();
    }

    fn read<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        read: impl FnOnce(&AtomicBool) -> Result<T, GitError> + Send + 'static,
        publish: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        let cancel = self.cancel.clone();
        let running = cancel.clone();
        let task = cx
            .background_executor()
            .spawn(async move { read(&running) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                match result {
                    Ok(value) => publish(view, value, cx),
                    Err(e) => {
                        if let Refresh::Loading(target) = view.refresh
                            && !matches!(view.body, Body::LoadingFile | Body::Error(_))
                        {
                            view.refresh = Refresh::Failed(target, e.to_string());
                        } else {
                            view.refresh = Refresh::Idle;
                            view.body = Body::Error(e.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.request.clone() else {
            return;
        };
        let target = self.refresh.target();
        let keep = target.or(self.selected).map(|i| self.files[i].path.clone());
        if self.comparison.is_none() || matches!(self.body, Body::LoadingFiles) {
            self.load(None, keep, cx);
            return;
        }
        let tree = self.tree.clone();
        let reversed = self.reversed;
        self.refresh = Refresh::Loading(target);
        self.read(
            cx,
            move |running| {
                let comparison = request.resolve(&tree, reversed, running)?;
                let (files, selected, body) = read_refresh(&comparison, keep.as_deref(), running)?;
                Ok((comparison, files, selected, body))
            },
            |view, (comparison, files, selected, body), cx| {
                let old_selection = view.selected.map(|i| &view.files[i].path);
                let new_selection = selected.map(|i| &files[i].path);
                if old_selection != new_selection {
                    view.x_offset.set(px(0.));
                    view.row_scroll = preview::rows();
                }
                let cursor = view
                    .files
                    .get(view.cursor)
                    .and_then(|old| files.iter().position(|file| file.path == old.path));
                let old_top = ((-view.files_scroll.0.borrow().base_handle.offset().y)
                    / FILE_ROW_HEIGHT)
                    .max(0.) as usize;
                if let Some(top) = view
                    .files
                    .get(old_top)
                    .and_then(|old| files.iter().position(|file| file.path == old.path))
                    && top != old_top
                {
                    view.files_scroll
                        .scroll_to_item_strict(top, ScrollStrategy::Top);
                }
                view.comparison = Some(comparison);
                view.files = files;
                view.selected = selected;
                view.cursor = cursor.or(selected).unwrap_or(0);
                view.body = body;
                view.refresh = Refresh::Idle;
                if let Some(index) = selected {
                    view.highlight(view.files[index].clone(), cx);
                }
            },
        );
    }

    fn swap(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.refresh, Refresh::Idle) {
            return;
        }
        let Some(mut comparison) = self.comparison.clone() else {
            return;
        };
        let keep = self.selected.map(|i| {
            let f = &self.files[i];
            f.old_path.as_ref().unwrap_or(&f.path).clone()
        });
        comparison.swap();
        self.reversed = !self.reversed;
        self.editor = None;
        self.load(Some(comparison), keep, cx);
        cx.emit(DiffEvent::Swapped);
    }

    fn load(&mut self, pinned: Option<Comparison>, keep: Option<PathBuf>, cx: &mut Context<Self>) {
        self.inspection = None;
        let Some(request) = self.request.clone() else {
            return;
        };
        self.body = Body::LoadingFiles;
        self.refresh = Refresh::Idle;
        self.files.clear();
        self.selected = None;
        self.comparison = pinned.clone();
        let tree = self.tree.clone();
        let reversed = self.reversed;
        self.read(
            cx,
            move |running| {
                let comparison = if let Some(comparison) = pinned {
                    comparison
                } else {
                    request.resolve(&tree, reversed, running)?
                };
                let files = comparison.files(running)?;
                Ok((comparison, files))
            },
            move |view, (comparison, files), cx| {
                view.comparison = Some(comparison);
                if std::mem::take(&mut view.pending_endpoint_edit) {
                    cx.emit(DiffEvent::EditedEndpoints);
                }
                let retained = files.iter().position(|f| Some(&f.path) == keep.as_ref());
                view.files = files;
                if view.files.is_empty() {
                    view.body = Body::Empty;
                } else {
                    view.select(retained.unwrap_or(0), retained.is_none(), cx);
                }
            },
        );
    }

    fn select(&mut self, index: usize, reset_scroll: bool, cx: &mut Context<Self>) {
        self.inspection = None;
        let (Some(comparison), Some(file)) =
            (self.comparison.clone(), self.files.get(index).cloned())
        else {
            return;
        };
        self.cursor = index;
        self.files_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
        if self.selected.is_some() && !matches!(self.body, Body::LoadingFile | Body::Error(_)) {
            self.refresh = Refresh::Loading(Some(index));
        } else {
            self.selected = Some(index);
            self.body = Body::LoadingFile;
            self.refresh = Refresh::Idle;
        }
        let syntax_file = file.clone();
        self.read(
            cx,
            move |running| read_file(&comparison, &file, running),
            move |view, body, cx| {
                if reset_scroll {
                    view.x_offset.set(px(0.));
                    view.row_scroll = preview::rows();
                }
                view.selected = Some(index);
                view.body = body;
                view.refresh = Refresh::Idle;
                view.highlight(syntax_file, cx);
            },
        );
    }

    fn highlight(&self, file: FileChange, cx: &mut Context<Self>) {
        let Body::Text(doc, _) = &self.body else {
            return;
        };
        if doc.lines.is_empty() {
            return;
        }
        let doc = doc.clone();
        let cancel = self.cancel.clone();
        let running = cancel.clone();
        let task = cx
            .background_executor()
            .spawn(async move { syntax::highlight(&doc, &file, &running) });
        cx.spawn(async move |view, cx| {
            if let Some(highlights) = task.await {
                let _ = view.update(cx, |view, cx| {
                    if !cancel.load(Ordering::Relaxed)
                        && let Body::Text(_, current) = &mut view.body
                    {
                        *current = Some(highlights);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn sides(&self) -> Option<(Endpoint, Endpoint)> {
        if let Some(Request::Pair(a, b)) = &self.request {
            return Some(if self.reversed {
                (b.clone(), a.clone())
            } else {
                (a.clone(), b.clone())
            });
        }
        self.comparison.as_ref().map(|c| {
            let (a, b) = c.endpoints();
            (a.clone(), b.clone())
        })
    }

    fn open_editor(&mut self, base: bool, window: &mut Window, cx: &mut Context<Self>) {
        let initial = self
            .sides()
            .and_then(|(a, b)| match if base { a } else { b } {
                Endpoint::Revision(r) => r.into_string().ok(),
                _ => None,
            })
            .unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(message("diff_reference"))
                .default_value(initial)
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.editor = Some(EndpointEditor { base, input });
        cx.notify();
    }

    fn finish_editor(
        &mut self,
        value: Option<Endpoint>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.take() else {
            return;
        };
        window.focus(&self.endpoint_focus[usize::from(!editor.base)], cx);
        if let Some(value) = value {
            let (a, b) = self
                .sides()
                .unwrap_or((Endpoint::Revision("HEAD".into()), Endpoint::Worktree));
            if editor.base {
                self.set_endpoints(value, b, cx);
            } else {
                self.set_endpoints(a, value, cx);
            }
        }
        cx.notify();
    }

    fn apply_revision(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            let name = editor.input.read(cx).value();
            if !name.is_empty() {
                self.finish_editor(Some(Endpoint::Revision(name.as_str().into())), window, cx);
            }
        }
    }

    fn editor_bar(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        let label = message(if editor.base {
            "diff_base"
        } else {
            "diff_target"
        });
        let mut bar = Toolbar::new("diff-endpoint-editor")
            .aria_label(label.clone())
            // The text field owns the Left and Right keys in this toolbar.
            .disabled(true)
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(label)
            .child(
                div().w(px(205.)).child(
                    Input::new(&editor.input)
                        .small()
                        .aria_label(message("diff_reference")),
                ),
            )
            .child(
                Button::new("diff-apply")
                    .small()
                    .label(message("diff_apply"))
                    .on_click(cx.listener(|this, _, w, cx| this.apply_revision(w, cx))),
            );
        for (key, end) in [
            ("diff_index", Endpoint::Index),
            ("diff_worktree", Endpoint::Worktree),
        ] {
            bar = bar.child(
                Button::new(key)
                    .small()
                    .ghost()
                    .label(message(key))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.finish_editor(Some(end.clone()), w, cx)
                    })),
            );
        }
        Some(
            bar.child(
                Button::new("diff-cancel")
                    .small()
                    .ghost()
                    .label(message("diff_cancel"))
                    .on_click(cx.listener(|this, _, w, cx| this.finish_editor(None, w, cx))),
            )
            .into_any_element(),
        )
    }

    fn comparison_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let path = literal(self.tree.root_path.as_os_str());
        let name = self
            .tree
            .root_path
            .file_name()
            .map(literal)
            .unwrap_or_else(|| path.clone());
        let mut bar = Toolbar::new("diff-comparison")
            .aria_label(message("diff_compare"))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .flex_shrink_0()
            .bg(cx.theme().muted)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id("diff-repo")
                    .role(Role::Group)
                    .aria_label(format!("{} · {path}", message("diff_repository")))
                    .max_w(px(205.))
                    .truncate()
                    .mr_2()
                    .font_weight(FontWeight::MEDIUM)
                    .child(name)
                    .tooltip(move |w, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(path.clone()).build(w, cx)
                    }),
            );
        let sides = self.sides();
        for (index, key) in ["diff_base", "diff_target"].into_iter().enumerate() {
            let value = sides.as_ref().map(|(a, b)| if index == 0 { a } else { b });
            let fallback = match (&self.request, index) {
                (Some(Request::Commit(id)), 1) => Some(Endpoint::Revision(id.clone())),
                _ => None,
            };
            let value = value.or(fallback.as_ref());
            let fallback = if index == 0 && matches!(self.request, Some(Request::Commit(_))) {
                message("diff_parent")
            } else {
                message("diff_select")
            };
            let brief = value
                .map(|v| endpoint_name(v, true))
                .unwrap_or_else(|| fallback.to_string());
            let full = value
                .map(|v| endpoint_name(v, false))
                .unwrap_or_else(|| brief.clone());
            let label = format!("{} · {brief}", message(key));
            let detail = format!("{} · {full}", message(key));
            if index == 1 {
                bar = bar.child(div().text_color(cx.theme().muted_foreground).child("→"));
            }
            bar = bar.child(
                Button::new(key)
                    .small()
                    .label(label)
                    .accessibility_label(detail.clone())
                    .tooltip(detail)
                    .track_focus(&self.endpoint_focus[index])
                    .on_click(
                        cx.listener(move |this, _, w, cx| this.open_editor(index == 0, w, cx)),
                    ),
            );
        }
        bar.child(
            Button::new("diff-swap")
                .small()
                .ghost()
                .label(message("diff_swap"))
                .disabled(
                    self.comparison.is_none()
                        || matches!(self.body, Body::LoadingFiles)
                        || !matches!(self.refresh, Refresh::Idle),
                )
                .on_click(cx.listener(|this, _, _, cx| this.swap(cx))),
        )
        .when(matches!(self.request, Some(Request::Pair(..))), |bar| {
            bar.child(
                Button::new("diff-exit-compare")
                    .small()
                    .ghost()
                    .label(message("diff_exit_compare"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DiffEvent::ExitComparison))),
            )
        })
    }

    fn toggle_expand(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.expanded = !self.expanded;
        self.files_open = false;
        cx.emit(DiffEvent::Expanded(self.expanded));
        window.focus(&self.expand_focus, cx);
        cx.notify();
    }

    fn activate_file(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.refresh.can_select_file() {
            return;
        }
        self.files_open = false;
        if !matches!(self.refresh, Refresh::Loading(Some(index)) if index == i)
            && (self.selected != Some(i) || self.refresh.target().is_some())
        {
            self.select(i, self.selected != Some(i), cx);
        } else if self.cursor != i {
            self.cursor = i;
            self.files_scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
        self.focus_file_navigation(window, cx);
        cx.notify();
    }

    fn focus_file_navigation(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(
            if window.viewport_size().width < NARROW_DIFF_WIDTH {
                &self.file_toggle
            } else {
                &self.file_focus
            },
            cx,
        );
    }

    fn file_menu(
        mut menu: PopupMenu,
        view: WeakEntity<Self>,
        file: &FileChange,
        request: &Option<Request>,
        cx: &App,
    ) -> PopupMenu {
        let Some(entity) = view.upgrade() else {
            return menu;
        };
        let this = entity.read(cx);
        let enabled =
            this.refresh.can_select_file() && this.request == *request && this.files.contains(file);
        for (label, inspect) in [("changes_review", false), ("inspect_history", true)] {
            let file = file.clone();
            let request = request.clone();
            menu = menu.item(target_item(
                message(label),
                enabled,
                view.clone(),
                move |this, w, cx| {
                    if !this.refresh.can_select_file() {
                        return false;
                    }
                    let Some(index) = this
                        .files
                        .iter()
                        .position(|current| this.request == request && current == &file)
                    else {
                        return false;
                    };
                    this.activate_file(index, w, cx);
                    if inspect {
                        this.open_file_history(file.clone(), w, cx);
                    }
                    true
                },
            ));
        }
        menu.item(copy_item(
            message("menu_copy_path"),
            this.tree.root_path.join(&file.path).display().to_string(),
        ))
    }

    fn file_list(&self, cx: &Context<Self>) -> impl IntoElement {
        let count = self.files.len();
        let label = t!("diff_changed", count = count).into_owned();
        let list = uniform_list(
            "diff-files",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, w, cx| {
                range
                    .filter_map(|i| {
                        let file = this.files.get(i)?;
                        let path = file_path(file);
                        let (symbol, key) = file_status(file.status);
                        let active = this.selected == Some(i);
                        let chosen = this.cursor == i;
                        let description = format!("{} · {path}", message(key));
                        let row = ListItem::new(("diff-file", i))
                            .w_full()
                            .role(Role::ListBoxOption)
                            .selected(active)
                            .aria_selected(active)
                            .accessibility_label(description.clone())
                            .aria_position_in_set(i + 1)
                            .aria_size_of_set(this.files.len())
                            .when(chosen, |r| r.aria_active_descendant())
                            .h(FILE_ROW_HEIGHT)
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .px_2()
                            .py_0()
                            .border_1()
                            .border_color(if chosen && this.file_focus.is_focused(w) {
                                cx.theme().ring
                            } else {
                                transparent_black()
                            })
                            .when(active, |r| {
                                r.text_color(cx.theme().sidebar_accent_foreground)
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().w(px(14.)).flex_shrink_0().child(symbol))
                                    .child(div().flex_1().min_w_0().truncate().child(path))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(cx.theme().muted_foreground)
                                            .child(message(key)),
                                    ),
                            )
                            .tooltip(move |w, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(description.clone())
                                    .build(w, cx)
                            })
                            .on_click(
                                cx.listener(move |this, _, w, cx| this.activate_file(i, w, cx)),
                            );
                        let file = file.clone();
                        let request = this.request.clone();
                        let view = cx.entity().downgrade();
                        Some(attach(row, move |menu, _, cx| {
                            Self::file_menu(menu, view.clone(), &file, &request, cx)
                        }))
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.files_scroll)
        .flex_1()
        .min_h_0();
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .px_2()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .font_weight(FontWeight::MEDIUM)
                    .child(Label::new(label.clone())),
            )
            .child(
                div()
                    .id("diff-files-region")
                    .role(Role::ListBox)
                    .aria_label(label)
                    .track_focus(&self.file_focus)
                    .relative()
                    .min_h_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, w, cx| {
                        if this.files.is_empty() {
                            return;
                        }
                        let last = this.files.len() - 1;
                        if context_menu::is_trigger(e) {
                            let row = this.cursor.min(last);
                            let file = this.files[row].clone();
                            let request = this.request.clone();
                            let view = cx.entity().downgrade();
                            let anchor = context_menu::list_anchor(&this.files_scroll, row);
                            cx.stop_propagation();
                            context_menu::show(w, cx, anchor, move |menu, _, cx| {
                                Self::file_menu(menu, view, &file, &request, cx)
                            });
                            return;
                        }
                        match e.keystroke.key.as_str() {
                            "up" => this.cursor = this.cursor.saturating_sub(1),
                            "down" => this.cursor = (this.cursor + 1).min(last),
                            "home" => this.cursor = 0,
                            "end" => this.cursor = last,
                            "enter" | "space" => this.activate_file(this.cursor, w, cx),
                            _ => return,
                        }
                        this.files_scroll
                            .scroll_to_item(this.cursor, ScrollStrategy::Nearest);
                        cx.notify();
                        cx.stop_propagation();
                    }))
                    .child(list)
                    .vertical_scrollbar(&self.files_scroll),
            )
    }

    fn review_bar(&self, narrow: bool, paired: bool, cx: &Context<Self>) -> impl IntoElement {
        let mut bar = Toolbar::new("diff-review-toolbar")
            .aria_label(message("diff_title"))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .flex_shrink_0()
            .border_b_1()
            .border_color(cx.theme().border);
        if narrow {
            bar = bar.child(
                Button::new("diff-files-toggle")
                    .small()
                    .ghost()
                    .label(message("diff_files"))
                    .track_focus(&self.file_toggle)
                    .aria_expanded(self.files_open)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.files_open = !this.files_open;
                        w.focus(
                            if this.files_open {
                                &this.file_focus
                            } else {
                                &this.file_toggle
                            },
                            cx,
                        );
                        cx.notify();
                    })),
            );
        }
        let selected_path = self.selected.and_then(|i| self.files.get(i)).map(|file| {
            let (symbol, key) = file_status(file.status);
            let path = file_path(file);
            format!("{symbol} {} · {path}", message(key))
        });
        bar = bar
            .child(
                div()
                    .id("diff-path")
                    .flex_1()
                    .min_w(px(60.))
                    .h(px(20.))
                    .line_height(px(20.))
                    .truncate()
                    .text_size(px(12.))
                    .when_some(selected_path, |d, label| {
                        d.role(Role::Group)
                            .aria_label(label.clone())
                            .child(label.clone())
                            .tooltip(move |w, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(label.clone())
                                    .build(w, cx)
                            })
                    }),
            )
            .child(self.inspect_button(cx));
        for (key, is_pair) in [("diff_pair", true), ("diff_unified", false)] {
            bar = bar.child(
                Button::new(key)
                    .small()
                    .ghost()
                    .label(message(key))
                    .selected(is_pair == paired)
                    .toggled(is_pair == paired)
                    .when(is_pair && (narrow || !self.fits_pair), |b| {
                        b.disabled(true).tooltip(message("diff_narrow"))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_layout(is_pair, this.fits_pair, cx);
                    })),
            );
        }
        bar.child(
            Button::new("diff-expand")
                .small()
                .ghost()
                .track_focus(&self.expand_focus)
                .label(message(if self.expanded {
                    "diff_restore"
                } else {
                    "diff_expand"
                }))
                .toggled(self.expanded)
                .on_click(cx.listener(|this, _, w, cx| this.toggle_expand(w, cx))),
        )
    }

    fn set_layout(&mut self, preference: bool, fits: bool, cx: &mut Context<Self>) {
        let previous = self.paired && self.fits_pair;
        if previous != (preference && fits)
            && let Body::Text(doc, _) = &self.body
        {
            let top = self.row_scroll.logical_scroll_top().item_ix;
            let anchor = doc.row_in_layout(top, previous).unwrap_or(0);
            self.row_scroll
                .reset_with_uniform_height(doc.rows(preference && fits).len(), px(20.));
            self.row_scroll.scroll_to(ListOffset {
                item_ix: anchor,
                offset_in_item: px(0.),
            });
        }
        self.paired = preference;
        self.fits_pair = fits;
        cx.notify();
    }

    fn resize_files(&mut self, width: Pixels, cx: &mut Context<Self>) {
        self.file_width = width.clamp(px(152.), px(460.));
        cx.notify();
    }

    fn file_divider(&self, cx: &Context<Self>) -> impl IntoElement {
        let more = cx.weak_entity();
        let less = more.clone();
        resize_handle("diff-divider", Axis::Horizontal)
            .inside(HandleEdge::Trailing)
            .on_drag(FileDivider, |_, _, _, cx| cx.new(|_| Empty))
            .focusable()
            .tab_stop(true)
            .role(Role::Splitter)
            .aria_orientation(Orientation::Vertical)
            .aria_label(message("diff_resize"))
            .aria_numeric_value(f32::from(self.file_width) as f64)
            .aria_min_numeric_value(152.)
            .aria_max_numeric_value(460.)
            .focus_visible(|s| s.bg(cx.theme().ring))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                let step = match e.keystroke.key.as_str() {
                    "left" => -16.,
                    "right" => 16.,
                    _ => return,
                };
                this.resize_files(this.file_width + px(step), cx);
                cx.stop_propagation();
            }))
            .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
                let _ = more.update(cx, |this, cx| {
                    this.resize_files(this.file_width + px(16.), cx)
                });
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
                let _ = less.update(cx, |this, cx| {
                    this.resize_files(this.file_width - px(16.), cx)
                });
            })
    }
}

fn line_kind(line: &DiffLine) -> (&'static str, &'static str) {
    match (line.old_number, line.new_number) {
        (None, Some(_)) => ("+", "diff_added"),
        (Some(_), None) => ("−", "diff_deleted"),
        _ => (" ", "diff_context"),
    }
}

fn line_source(line: &DiffLine) -> String {
    String::from_utf8_lossy(&line.content).replace('\t', "    ")
}

pub(super) fn display_columns(line: &DiffLine) -> usize {
    line.content.len()
        + 3 * line.content.iter().filter(|&&b| b == b'\t').count()
        + usize::from(line.no_newline) * 4
}

pub(super) fn line_excerpt(text: &str) -> String {
    if text.len() <= LONG_LINE_BYTES {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(PAINT_LINE_BYTES);
    format!("{}…", &text[..end])
}

#[derive(Clone, Copy)]
pub(super) struct LinePan {
    pub(super) offset: Option<Pixels>,
    pub(super) advance: Pixels,
}

pub(super) struct PaintedLine {
    pub(super) text: String,
    pub(super) offset: Pixels,
    pub(super) start: usize,
    pub(super) len: usize,
}

pub(super) fn paint_line(line: &DiffLine, pan: Option<LinePan>) -> PaintedLine {
    let offset = pan.and_then(|pan| pan.offset).unwrap_or(px(0.));
    let bytes = &line.content;
    if pan.is_none() || bytes.len() <= LONG_LINE_BYTES {
        let mut text = line_source(line);
        let len = text.len();
        if line.no_newline {
            text.push_str("  ⏎̸");
        }
        return PaintedLine {
            text,
            offset,
            start: 0,
            len,
        };
    }
    let pan = pan.unwrap();
    if !bytes.iter().all(|b| (b' '..=b'~').contains(b)) {
        let mut text = line_source(line);
        // Keep the exact glyph layout after the first pan so returning left can reuse it.
        if pan.offset.is_none() && text.len() > LONG_LINE_BYTES {
            text = line_excerpt(&text);
            return PaintedLine {
                len: text.len() - '…'.len_utf8(),
                text,
                offset,
                start: 0,
            };
        }
        let len = text.len();
        if line.no_newline {
            text.push_str("  ⏎̸");
        }
        return PaintedLine {
            text,
            offset,
            start: 0,
            len,
        };
    }

    // Keep some context for shaping at the left edge. The original bytes still back copy and search.
    let column = (f32::from(offset) / f32::from(pan.advance)) as usize;
    let start = column.saturating_sub(8).min(bytes.len());
    let end = (start + PAINT_LINE_BYTES).min(bytes.len());
    let mut text = String::from_utf8_lossy(&bytes[start..end]).into_owned();
    if end == bytes.len() && line.no_newline {
        text.push_str("  ⏎̸");
    }
    PaintedLine {
        text,
        offset: offset - pan.advance * start as f32,
        start,
        len: end - start,
    }
}

pub(super) fn diff_column_advance(cx: &App) -> Pixels {
    let text = cx.text_system();
    let font = text.resolve_font(&font(cx.theme().mono_font_family.clone()));
    text.advance(font, px(13.), '0')
        .ok()
        .map(|size| size.width)
        .filter(|width| *width > px(0.))
        .unwrap_or(px(8.))
}

pub(super) fn describe(line: &DiffLine) -> String {
    let mut parts = vec![message(line_kind(line).1).to_string()];
    if let Some(n) = line.old_number {
        parts.push(t!("diff_old_line", line = n).into_owned());
    }
    if let Some(n) = line.new_number {
        parts.push(t!("diff_new_line", line = n).into_owned());
    }
    parts.push(String::from_utf8_lossy(&line.content).into_owned());
    if line.no_newline {
        parts.push(message("diff_no_newline").to_string());
    }
    parts.join(" · ")
}

pub(super) fn line_cell(
    line: Option<&DiffLine>,
    numbers: [bool; 2],
    pan: Option<LinePan>,
    highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    cx: &App,
) -> Div {
    line_cell_with_code(line, numbers, cx, |line| {
        let painted = paint_line(line, pan);
        let visible = painted.start..(painted.start + painted.len);
        let highlights = highlights.into_iter().filter_map(move |(range, style)| {
            let start = range.start.max(visible.start);
            let end = range.end.min(visible.end);
            (start < end).then(|| (start - visible.start..end - visible.start, style))
        });
        div()
            .w_full()
            .min_w_0()
            .relative()
            .left(-painted.offset)
            .when(pan.is_some(), |d| d.whitespace_nowrap())
            .when(pan.is_none(), |d| {
                d.flex().flex_col().items_stretch().whitespace_normal()
            })
            .child(StyledText::new(painted.text).with_highlights(highlights))
            .into_any_element()
    })
    .when(pan.is_none(), |d| d.items_start().h_auto())
}

pub(super) fn line_cell_with_code(
    line: Option<&DiffLine>,
    numbers: [bool; 2],
    cx: &App,
    code: impl FnOnce(&DiffLine) -> AnyElement,
) -> Div {
    let mut cell = div()
        .flex()
        .items_center()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden();
    let Some(line) = line else {
        return cell.bg(cx.theme().muted);
    };
    let (symbol, kind) = line_kind(line);
    let dark = cx.theme().is_dark();
    let (bg, fg) = match kind {
        "diff_added" if dark => (0x15372c, 0x8de3b3),
        "diff_added" => (0xe2f5ea, 0x135a3a),
        "diff_deleted" if dark => (0x442632, 0xffb2bc),
        "diff_deleted" => (0xfbe8ea, 0x8e2b39),
        _ => (0, 0),
    };
    if bg != 0 {
        cell = cell.bg(rgb(bg)).text_color(rgb(fg));
    }
    for (show, num) in numbers.into_iter().zip([line.old_number, line.new_number]) {
        if show {
            cell = cell.child(
                div()
                    .w(px(52.))
                    .pr_1()
                    .flex_none()
                    .text_right()
                    .when(bg == 0, |d| d.text_color(cx.theme().muted_foreground))
                    .child(num.map(|n| n.to_string()).unwrap_or_default()),
            );
        }
    }
    cell.child(div().w(px(18.)).text_center().flex_none().child(symbol))
        .child(div().flex_1().min_w_0().overflow_hidden().child(code(line)))
}

impl DiffView {
    fn body_element(&self, paired: bool, cx: &Context<Self>) -> AnyElement {
        let label = match &self.body {
            Body::PickCommit => "diff_pick",
            Body::LoadingFiles | Body::LoadingFile => {
                let key = if matches!(self.body, Body::LoadingFiles) {
                    "diff_loading_files"
                } else {
                    "diff_loading_file"
                };
                return div()
                    .id("diff-initial-progress")
                    .flex_none()
                    .child(panel_feedback(Some(message(key)), None).mx_3().mt_2())
                    .into_any_element();
            }
            Body::Empty => "diff_empty",
            Body::Binary => "diff_binary",
            Body::Conflict => "diff_unmerged",
            Body::Error(error) => {
                return review_error(
                    "diff_error",
                    error,
                    Button::new("diff-retry")
                        .small()
                        .label(message("diff_retry"))
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                );
            }
            Body::Text(doc, _) if doc.lines.is_empty() => "diff_metadata",
            Body::Text(doc, _) => return self.code(doc, paired, cx),
        };
        div()
            .id("diff-feedback")
            .role(Role::Status)
            .aria_label(message(label))
            .p_3()
            .child(
                EmptyState::new()
                    .flex_none()
                    .items_stretch()
                    .text_left()
                    .gap_0()
                    .p_0()
                    .border_0()
                    .child(Label::new(message(label))),
            )
            .into_any_element()
    }

    fn code(&self, doc: &Document, paired: bool, cx: &Context<Self>) -> AnyElement {
        let count = doc.rows(paired).len();
        let mut heading = div()
            .flex()
            .items_center()
            .h(px(25.))
            .flex_shrink_0()
            .bg(cx.theme().muted)
            .border_b_1()
            .border_color(cx.theme().border)
            .text_size(px(12.))
            .text_color(cx.theme().muted_foreground);
        for (key, symbol, kind) in [
            ("diff_base", "−", "diff_deleted"),
            ("diff_target", "+", "diff_added"),
        ] {
            heading = heading.child(
                Label::new(format!("{}   {symbol} {}", message(key), message(kind)))
                    .id(key)
                    .when(paired, |label| label.flex_1())
                    .px_2()
                    .text_color(cx.theme().muted_foreground),
            );
        }
        if self.row_scroll.item_count() != count {
            self.row_scroll.reset_with_uniform_height(count, px(20.));
        }
        let advance = diff_column_advance(cx);
        let horizontal = (!preview::wrapping(cx)).then(|| {
            HorizontalPan::new(
                &self.row_scroll,
                &self.x_offset,
                advance * doc.max_columns as f32,
                px(if paired { 70. } else { 122. }),
                paired,
            )
        });
        let row_horizontal = horizontal.clone();
        let key_horizontal = horizontal.clone();
        let code = list(
            self.row_scroll.clone(),
            cx.processor(move |this, i, _, cx| {
                let Body::Text(doc, highlights) = &this.body else {
                    return Empty.into_any_element();
                };
                let dark = cx.theme().is_dark();
                let pan = row_horizontal.as_ref().map(|horizontal| {
                    let offset = horizontal.position();
                    LinePan {
                        offset: (offset > px(0.)).then_some(offset),
                        advance,
                    }
                });
                let paint = |side: usize, row: Option<usize>| {
                    highlights
                        .as_ref()
                        .and_then(|all| all[side].get(row?))
                        .into_iter()
                        .flatten()
                        .map(move |span| span.style(dark))
                };
                let Some(row) = doc.rows(paired).get(i).copied() else {
                    return Empty.into_any_element();
                };
                let mut view = div()
                    .id(("diff-line", i))
                    .role(Role::Row)
                    .aria_row_index(i)
                    .flex()
                    .w_full()
                    .min_h(px(20.))
                    .when(pan.is_some(), |row| row.h(px(20.)).whitespace_nowrap())
                    .when_some(row_horizontal.clone(), |row, pan| {
                        row.on_scroll(move |e, w, cx| pan.wheel(e, w, cx))
                    })
                    .line_height(px(20.))
                    .text_size(px(13.))
                    .font_family(cx.theme().mono_font_family.clone())
                    .overflow_hidden();
                match row {
                    Row::Hunk(h) => {
                        let header = doc.headers[h].clone();
                        view = view
                            .bg(cx.theme().muted)
                            .text_color(cx.theme().muted_foreground)
                            .px_2()
                            .aria_label(header.clone())
                            .child(header);
                    }
                    Row::Lines(a, b) => {
                        let left = a.map(|n| &doc.lines[n]);
                        let right = b.map(|n| &doc.lines[n]);
                        let mut labels = Vec::new();
                        if let Some(l) = left {
                            labels.push(describe(l));
                        }
                        if b != a
                            && let Some(r) = right
                        {
                            labels.push(describe(r));
                        }
                        view = view.aria_label(labels.join(" / "));
                        if paired {
                            view = view
                                .child(line_cell(left, [true, false], pan, paint(0, a), cx))
                                .child(Separator::vertical().w(px(1.)))
                                .child(line_cell(right, [false, true], pan, paint(1, b), cx));
                        } else {
                            view = view.child(line_cell(
                                left.or(right),
                                [true, true],
                                pan,
                                paint(usize::from(b.is_some()), b.or(a)),
                                cx,
                            ));
                        }
                    }
                }
                let doc = doc.clone();
                attach(view, move |menu, _, _| {
                    menu.item(copy_item(message("menu_copy_text"), doc.row_text(row)))
                })
                .into_any_element()
            }),
        )
        .flex_1()
        .min_h_0();
        div()
            .id("diff-code")
            .role(Role::Table)
            .aria_label(message("diff_code"))
            .aria_row_count(count)
            .track_focus(&self.review_focus)
            .size_full()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .border_1()
            .border_color(transparent_black())
            .focus_visible(|s| s.border_color(cx.theme().ring))
            .when_some(horizontal.clone(), |d, pan| {
                d.on_scroll(move |e, w, cx| pan.wheel(e, w, cx))
            })
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, w, cx| {
                let top = this.row_scroll.logical_scroll_top().item_ix;
                let page = this.row_scroll.viewport_bounds().size.height;
                if context_menu::is_trigger(e) {
                    if let Body::Text(doc, _) = &this.body
                        && let Some(row) = doc.rows(paired).get(top)
                    {
                        let text = doc.row_text(*row);
                        let anchor = preview::menu_anchor(&this.row_scroll, top);
                        cx.stop_propagation();
                        context_menu::show(w, cx, anchor, move |menu, _, _| {
                            menu.item(copy_item(message("menu_copy_text"), text))
                        });
                    }
                    return;
                }
                match e.keystroke.key.as_str() {
                    "up" => this.row_scroll.scroll_by(-px(20.)),
                    "down" => this.row_scroll.scroll_by(px(20.)),
                    "pageup" => this.row_scroll.scroll_by(-page),
                    "pagedown" => this.row_scroll.scroll_by(page),
                    "home" => this.row_scroll.scroll_to(ListOffset::default()),
                    "end" => this.row_scroll.scroll_to_end(),
                    "left" | "right" if key_horizontal.is_some() => {
                        let delta = if e.keystroke.key == "left" {
                            -px(64.)
                        } else {
                            px(64.)
                        };
                        key_horizontal.as_ref().unwrap().move_by(delta, w);
                    }
                    _ => return,
                }
                cx.notify();
                cx.stop_propagation();
            }))
            .child(heading)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(code)
                    .vertical_scrollbar(&self.row_scroll)
                    .when_some(horizontal, |d, pan| d.horizontal_scrollbar(&pan)),
            )
            .into_any_element()
    }
}

fn review_error(key: &'static str, error: &str, retry: Button) -> AnyElement {
    let title = message(key);
    div()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .id("review-error")
                .role(Role::Alert)
                .aria_label(format!("{title} · {error}"))
                .flex_1()
                .min_h_0()
                .child(Alert::error("review-alert", error.to_owned()).title(title))
                .overflow_y_scrollbar(),
        )
        .child(div().flex().flex_none().child(retry))
        .into_any_element()
}

impl Render for DiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(pane) = self.inspection_pane(cx) {
            return pane;
        }
        let narrow = window.viewport_size().width < NARROW_DIFF_WIDTH;
        let paired = self.paired && self.fits_pair && !narrow;
        let fits = self.fits_pair;
        let view = cx.weak_entity();
        let review = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .on_children_prepainted(move |bounds, w, _| {
                if let Some(area) = bounds.first() {
                    let next = area.size.width >= px(720.) && !narrow;
                    if next != fits {
                        let view = view.clone();
                        w.on_next_frame(move |_, cx| {
                            let _ = view.update(cx, |v, cx| {
                                if v.fits_pair != next {
                                    v.set_layout(v.paired, next, cx);
                                }
                            });
                        });
                    }
                }
            })
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .child(self.body_element(paired, cx)),
            );
        let mut content = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .overflow_hidden()
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<FileDivider>, _, cx| {
                    this.resize_files(event.event.position.x - event.bounds.origin.x, cx);
                }),
            );
        if !narrow || self.files_open {
            content = content.child(
                div()
                    .when(narrow, |d| d.flex_1())
                    .when(!narrow, |d| d.relative().w(self.file_width).flex_none())
                    .min_h_0()
                    .border_r_1()
                    .border_color(cx.theme().border)
                    .child(self.file_list(cx))
                    .when(!narrow, |d| d.child(self.file_divider(cx))),
            );
        }
        if !narrow || !self.files_open {
            content = content.child(review);
        }
        let target = self.refresh.target().and_then(|i| self.files.get(i));
        let (progress, notice) = match &self.refresh {
            Refresh::Idle => (None, None),
            Refresh::Loading(_) => (
                Some(target.map_or_else(
                    || message("diff_loading_files"),
                    |file| format!("{} · {}", message("diff_loading_file"), file_path(file)).into(),
                )),
                None,
            ),
            Refresh::Failed(_, error) => (
                None,
                Some((
                    Role::Alert,
                    target.map_or_else(
                        || format!("{} · {error}", message("diff_error")).into(),
                        |file| {
                            format!("{} · {} · {error}", message("diff_error"), file_path(file))
                                .into()
                        },
                    ),
                )),
            ),
        };
        let feedback = panel_feedback(progress, notice)
            .when(matches!(self.refresh, Refresh::Failed(..)), |row| {
                row.right(
                    Button::new("diff-refresh-retry")
                        .small()
                        .label(message("diff_retry"))
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
            })
            .px_2();
        div()
            .id("diff-view")
            .role(Role::Region)
            .aria_label(message("diff_title"))
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "enter"
                    && this
                        .editor
                        .as_ref()
                        .is_some_and(|editor| editor.input.read(cx).focus_handle(cx).is_focused(w))
                {
                    this.apply_revision(w, cx);
                    cx.stop_propagation();
                } else if e.keystroke.key == "escape" {
                    if this.editor.is_some() {
                        this.finish_editor(None, w, cx);
                    } else if this.files_open {
                        this.files_open = false;
                        w.focus(&this.file_toggle, cx);
                        cx.notify();
                    } else if this.expanded {
                        this.toggle_expand(w, cx);
                    } else {
                        return;
                    }
                    cx.stop_propagation();
                }
            }))
            .child(self.comparison_bar(cx))
            .children(self.editor_bar(cx))
            .child(self.review_bar(narrow, paired, cx))
            .child(content)
            .child(feedback)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AtomicBool, Body, Comparison, DiffLine, Document, Endpoint, FileDiff, GitError, LinePan,
        Ordering, Path, Row, Worktree, line_excerpt, paint_line, px, read_refresh,
    };
    use crate::git::support::GitFixture;
    use std::fs;

    #[test]
    fn long_line_paints_at_the_scroll_column_without_changing_clipboard_text() {
        let content = format!("{}marker", "a".repeat(30_000));
        let line = DiffLine {
            content: content.clone().into_bytes(),
            old_number: None,
            new_number: Some(1),
            no_newline: true,
        };
        let pan = |offset| {
            Some(LinePan {
                offset,
                advance: px(8.),
            })
        };
        let middle = paint_line(&line, pan(Some(px(120_000.))));
        assert_eq!(middle.text.len(), super::PAINT_LINE_BYTES);
        assert_eq!(middle.offset, px(64.));
        assert_eq!(middle.start, 14_992);
        let end = paint_line(&line, pan(Some(px(240_000.)))).text;
        assert_eq!(end, "aaaaaaaamarker  ⏎̸");
        assert_eq!(
            Document {
                lines: vec![line],
                ..Document::default()
            }
            .row_text(Row::Lines(None, Some(0))),
            content
        );

        let unicode = "中文".repeat(4_000);
        let prefix = line_excerpt(&unicode);
        assert!(prefix.len() < 4_100);
        assert!(unicode.starts_with(prefix.strip_suffix('…').unwrap()));
        let unicode_line = DiffLine {
            content: unicode.clone().into_bytes(),
            old_number: None,
            new_number: Some(1),
            no_newline: false,
        };
        assert_eq!(paint_line(&unicode_line, None).text, unicode);
        assert_eq!(paint_line(&unicode_line, pan(None)).text, prefix);
        assert_eq!(paint_line(&unicode_line, pan(Some(px(64.)))).text, unicode);
        assert_eq!(paint_line(&unicode_line, pan(Some(px(0.)))).text, unicode);
    }

    #[test]
    fn refresh_pairs_the_retained_path_with_its_new_diff() {
        let fixture = GitFixture::new();
        let keep = fixture.repo.join("z-keep");
        let first = fixture.repo.join("a-first");
        fs::write(&keep, "old\n").unwrap();
        fs::write(&first, "first\n").unwrap();
        fixture.git(&fixture.repo, ["add", "--", "a-first", "z-keep"]);
        let active = AtomicBool::new(false);
        let tree = Worktree::discover(&fixture.repo).unwrap();
        let compare =
            Comparison::between(&tree, Endpoint::Index, Endpoint::Worktree, &active).unwrap();
        fs::write(&keep, "new\n").unwrap();
        let (files, selected, _) = read_refresh(&compare, None, &active).unwrap();
        assert_eq!(files[selected.unwrap()].path, Path::new("z-keep"));

        fs::write(&first, "first changed\n").unwrap();
        let (files, selected, body) =
            read_refresh(&compare, Some(Path::new("z-keep")), &active).unwrap();
        assert_eq!(selected, Some(1));
        assert_eq!(files[1].path, Path::new("z-keep"));
        let Body::Text(doc, _) = body else {
            panic!("expected text diff")
        };
        assert_eq!(doc.lines[1].content, b"new");

        fs::write(&keep, "old\n").unwrap();
        let (files, selected, _) =
            read_refresh(&compare, Some(Path::new("z-keep")), &active).unwrap();
        assert_eq!(files[selected.unwrap()].path, Path::new("a-first"));
    }

    #[test]
    fn real_patch_keeps_line_alignment_and_cursor_when_changing_layout() {
        let fixture = GitFixture::new();
        let path = fixture.repo.join("example");
        fs::write(&path, "one\nold\nend\n").unwrap();
        fixture.git(&fixture.repo, ["add", "--", "example"]);
        fixture.git(&fixture.repo, ["commit", "-m", "base"]);
        fs::write(&path, "one\nnew\nextra\nend\n").unwrap();
        let tree = Worktree::discover(&fixture.repo).unwrap();
        let active = AtomicBool::new(false);
        let compare =
            Comparison::between(&tree, Endpoint::Index, Endpoint::Worktree, &active).unwrap();
        let change = compare.files(&active).unwrap().remove(0);
        let FileDiff::Text(hunks) = compare.file_diff(&change, &active).unwrap() else {
            panic!("expected text")
        };
        let doc = Document::build(hunks, &active).unwrap();
        assert_eq!((doc.unified.len(), doc.paired.len()), (6, 5));
        let Row::Lines(Some(left), Some(right)) = doc.paired[2] else {
            panic!("replacement must occupy one row")
        };
        assert_eq!(
            (&doc.lines[left].content, &doc.lines[right].content),
            (&b"old".to_vec(), &b"new".to_vec())
        );
        assert_eq!(doc.row_in_layout(3, false), Some(2));
        assert_eq!(doc.row_in_layout(2, true), Some(2));
        active.store(true, Ordering::Relaxed);
        assert!(matches!(compare.files(&active), Err(GitError::Cancelled)));
    }

    #[cfg(unix)]
    #[test]
    fn display_distinguishes_native_paths_with_different_invalid_bytes() {
        use super::literal;
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        assert_ne!(
            literal(OsStr::from_bytes(b"dir/\xff")),
            literal(OsStr::from_bytes(b"dir/\xfe"))
        );
        assert_eq!(literal(OsStr::new("仓库/名称")), "仓库/名称");
        assert!(!literal(OsStr::new("file\nname")).contains('\n'));
    }
}
