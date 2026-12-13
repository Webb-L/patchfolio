mod render;

use super::{Page, Workspace, context_menu::confirm_target, message};
use crate::git::{
    GitError, Progress,
    operations::{
        BisectAction, BisectOrigin, BisectPhase, BisectSession, Conflict, ConflictFile,
        ConflictMode, ConflictReview, ConflictStage, MergeResult, Operation, OperationKind,
        OperationRequest, PreparedOperation, RebaseAction, RebaseStep, RecoveryAction, ResetMode,
    },
    repository::{RefreshBatch, RefreshQueue, Worktree, WorktreeEntry, WriteError},
};
use gpui_kit::{
    component::{
        WindowExt,
        button::{Button, ButtonVariant, ButtonVariants},
        input::{EditorState, InputState},
    },
    prelude::*,
    *,
};
use rust_i18n::t;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryAction {
    Merge,
    Rebase,
    InteractiveRebase,
    CherryPick,
    Revert,
    Reset(ResetMode),
}

impl HistoryAction {
    const ACTIONS: [Self; 6] = [
        Self::Merge,
        Self::Rebase,
        Self::InteractiveRebase,
        Self::CherryPick,
        Self::Revert,
        Self::Reset(ResetMode::Mixed),
    ];

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Merge => "git_merge",
            Self::Rebase => "git_rebase",
            Self::InteractiveRebase => "git_rebase_interactive",
            Self::CherryPick => "git_cherry_pick",
            Self::Revert => "git_revert",
            Self::Reset(_) => "git_reset",
        }
    }

    fn request(self, target: OsString, mainline: Option<NonZeroU32>) -> OperationRequest {
        match self {
            Self::Merge => OperationRequest::Merge(target),
            Self::Rebase => OperationRequest::Rebase(target),
            Self::InteractiveRebase => OperationRequest::InteractiveRebase(target),
            Self::CherryPick => OperationRequest::CherryPick {
                commit: target,
                mainline,
            },
            Self::Revert => OperationRequest::Revert {
                commit: target,
                mainline,
            },
            Self::Reset(mode) => OperationRequest::Reset { target, mode },
        }
    }
}

#[derive(Clone)]
pub(super) struct OpenOperations {
    pub tree: Worktree,
    pub seed: Option<(HistoryAction, OsString)>,
    pub conflict: Option<PathBuf>,
}

impl OpenOperations {
    pub(super) fn new(tree: Worktree) -> Self {
        Self {
            tree,
            seed: None,
            conflict: None,
        }
    }
}

impl Workspace {
    pub(super) fn open_operations(
        &mut self,
        request: &OpenOperations,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = match &self.operations {
            Some(view) if view.read(cx).tree == request.tree => view.clone(),
            _ => {
                let view = cx.new(|cx| {
                    OperationsView::new(request.tree.clone(), self.refresh.clone(), w, cx)
                });
                cx.observe(&view, |_, _, cx| cx.notify()).detach();
                self.operations = Some(view.clone());
                view
            }
        };
        self.operations_back = self.page;
        self.operations_focus = w.focused(cx);
        view.update(cx, |view, cx| {
            if let Some((action, target)) = &request.seed {
                view.action = *action;
                view.show_bisect = false;
                view.plan = None;
                view.target.update(cx, |input, cx| {
                    input.set_value(target.to_string_lossy().into_owned(), w, cx)
                });
                view.native_target = Some((target.clone(), view.target.read(cx).value()));
                view.mainline
                    .update(cx, |input, cx| input.set_value("", w, cx));
                view.notice = None;
            }
            if let Some(path) = &request.conflict {
                view.preferred = Some(path.clone());
            }
            view.reload(w, cx);
        });
        self.show(Page::Operations, w, cx);
    }
}

struct State {
    worktree: WorktreeEntry,
    operation: Option<Operation>,
    conflicts: Vec<Conflict>,
    bisect: Option<BisectSession>,
}

impl State {
    fn read(tree: &Worktree, cancel: &AtomicBool) -> Result<Self, GitError> {
        let worktree = tree
            .worktrees()?
            .into_iter()
            .find(|entry| entry.path == tree.root_path)
            .ok_or_else(|| std::io::Error::other("Worktree disappeared"))?;
        Ok(Self {
            worktree,
            operation: tree
                .operation()?
                .filter(|operation| operation.kind != OperationKind::Bisect),
            conflicts: tree.conflicts(cancel)?,
            bisect: tree.bisect_session()?,
        })
    }
}

#[derive(Clone, Copy)]
enum Command {
    Start(HistoryAction),
    Abort(OperationKind),
    Continue,
}

impl Command {
    fn key(self) -> &'static str {
        match self {
            Self::Start(action) => action.key(),
            Self::Abort(_) => "git_abort",
            Self::Continue => "git_continue",
        }
    }

    fn risk(self) -> &'static str {
        match self {
            Self::Start(HistoryAction::Merge) => "git_merge_risk",
            Self::Start(HistoryAction::Rebase | HistoryAction::InteractiveRebase) => {
                "git_rebase_risk"
            }
            Self::Start(HistoryAction::CherryPick) => "git_cherry_pick_risk",
            Self::Start(HistoryAction::Revert) => "git_revert_risk",
            Self::Start(HistoryAction::Reset(mode)) => reset_risk(mode),
            Self::Abort(_) => "git_abort_risk",
            Self::Continue => "git_continue_risk",
        }
    }

    fn destructive(self) -> bool {
        matches!(
            self,
            Self::Abort(_) | Self::Start(HistoryAction::Reset(ResetMode::Hard))
        )
    }
}

struct Plan {
    command: Command,
    operation: PreparedOperation,
    target: Option<String>,
    steps: Option<Vec<RebaseStep>>,
}

enum Notice {
    Invalid(&'static str),
    Failed(WriteError),
    Done(&'static str),
    Paused(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Stage(ConflictStage),
    Result,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Edit,
    Take(ConflictStage),
    Delete,
}

#[derive(Clone)]
struct Draft {
    text: SharedString,
    choice: Choice,
}

struct Preview {
    review: Arc<ConflictReview>,
    initial: SharedString,
    editable: bool,
    executable: bool,
    text_sides: [bool; 3],
}

struct PreviewRead {
    path: PathBuf,
    cancel: Arc<AtomicBool>,
}

impl Drop for PreviewRead {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

const STAGES: [ConflictStage; 3] = [
    ConflictStage::Base,
    ConflictStage::Current,
    ConflictStage::Incoming,
];

pub(super) struct OperationsView {
    tree: Worktree,
    queue: RefreshQueue,
    action: HistoryAction,
    target: Entity<InputState>,
    native_target: Option<(OsString, SharedString)>,
    mainline: Entity<InputState>,
    show_bisect: bool,
    bisect_good: Entity<InputState>,
    bisect_bad: Entity<InputState>,
    state: Option<State>,
    load_error: Option<GitError>,
    loading: Option<Arc<AtomicBool>>,
    reading: Option<PreviewRead>,
    running: Option<(&'static str, Option<Progress>)>,
    notice: Option<Notice>,
    plan: Option<Plan>,
    preferred: Option<PathBuf>,
    selected: Option<PathBuf>,
    preview: Option<Preview>,
    preview_error: Option<WriteError>,
    source: Source,
    choice: Choice,
    editor: Entity<EditorState>,
    versions: [Entity<EditorState>; 3],
    drafts: BTreeMap<PathBuf, Draft>,
    resolved: BTreeSet<PathBuf>,
}

impl Drop for OperationsView {
    fn drop(&mut self) {
        cancel(&mut self.loading);
    }
}

impl OperationsView {
    fn new(tree: Worktree, queue: RefreshQueue, w: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            tree,
            queue,
            action: HistoryAction::Merge,
            target: cx.new(|cx| InputState::new(w, cx)),
            native_target: None,
            mainline: cx.new(|cx| InputState::new(w, cx)),
            show_bisect: false,
            bisect_good: cx.new(|cx| InputState::new(w, cx)),
            bisect_bad: cx.new(|cx| InputState::new(w, cx)),
            state: None,
            load_error: None,
            loading: None,
            reading: None,
            running: None,
            notice: None,
            plan: None,
            preferred: None,
            selected: None,
            preview: None,
            preview_error: None,
            source: Source::Result,
            choice: Choice::Edit,
            editor: cx.new(|cx| super::preview::editor(w, cx).line_number(true)),
            versions: std::array::from_fn(|_| {
                cx.new(|cx| super::preview::editor(w, cx).line_number(true))
            }),
            drafts: BTreeMap::new(),
            resolved: BTreeSet::new(),
        }
    }

    pub(super) fn running(&self) -> bool {
        self.running.is_some()
    }

    pub(super) fn affected_by(&self, batch: &RefreshBatch) -> bool {
        batch.worktrees.contains(&self.tree)
            || batch.repositories.contains(&self.tree.common_git_dir)
            || batch.worktree_refs.contains(&self.tree)
    }

    pub(super) fn reload(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        let cancel = request(&mut self.loading);
        let read = cancel.clone();
        let tree = self.tree.clone();
        let work = cx
            .background_executor()
            .spawn(async move { State::read(&tree, &read) });
        cx.spawn_in(w, async move |view, cx| {
            let result = work.await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let _ = view.update_in(cx, |view, w, cx| {
                view.loading = None;
                match result {
                    Ok(state) => view.loaded(state, w, cx),
                    Err(error) => view.load_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn loaded(&mut self, state: State, w: &mut Window, cx: &mut Context<Self>) {
        self.load_error = None;
        if state.bisect.is_some() {
            self.show_bisect = true;
            self.plan = None;
        }
        if state.operation.is_none() {
            self.resolved.clear();
        }
        self.resolved
            .retain(|path| !state.conflicts.iter().any(|file| file.path() == path));
        let requested = self
            .reading
            .as_ref()
            .map(|read| read.path.as_path())
            .or(self.selected.as_deref());
        let preferred = self.preferred.take();
        let file = preferred
            .as_deref()
            .or(requested)
            .and_then(|path| state.conflicts.iter().find(|file| file.path() == path))
            .or_else(|| state.conflicts.first())
            .cloned();
        let request_matches = file
            .as_ref()
            .is_some_and(|file| Some(file.path()) == requested);
        if let Some(preview) = &self.preview {
            let reviewed = preview.review.conflict();
            match state
                .conflicts
                .iter()
                .find(|file| file.path() == reviewed.path())
            {
                Some(file) if file.stages() != reviewed.stages() => {
                    self.preview_error = Some(WriteError::Stale);
                }
                Some(_) => {}
                None => {
                    self.remember_draft(cx);
                    self.preview = None;
                    self.selected = file.as_ref().map(|file| file.path().to_owned());
                    self.preview_error = None;
                }
            }
        }
        self.state = Some(state);
        if let Some(file) = file {
            if !request_matches
                || (self.preview.is_none()
                    && self.reading.is_none()
                    && self.preview_error.is_none())
            {
                self.read_file(file, w, cx);
            }
        } else {
            self.remember_draft(cx);
            self.selected = None;
            self.preview = None;
            self.preview_error = None;
            self.reading = None;
        }
    }

    fn remember_draft(&mut self, cx: &App) {
        if let (Some(path), Some(preview)) = (&self.selected, &self.preview) {
            let text = self.editor.read(cx).value();
            if text != preview.initial || self.choice != Choice::Edit {
                self.drafts.insert(
                    path.clone(),
                    Draft {
                        text,
                        choice: self.choice,
                    },
                );
            } else {
                self.drafts.remove(path);
            }
        }
    }

    fn read_file(&mut self, file: Conflict, w: &mut Window, cx: &mut Context<Self>) {
        self.read_file_with_choice(file, None, w, cx);
    }

    fn read_file_with_choice(
        &mut self,
        file: Conflict,
        choice: Option<Choice>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running() {
            return;
        }
        self.remember_draft(cx);
        if self.preview.is_none() {
            self.selected = Some(file.path().to_owned());
            self.source = Source::Result;
        }
        self.preview_error = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.reading = Some(PreviewRead {
            path: file.path().to_owned(),
            cancel: cancel.clone(),
        });
        let read = cancel.clone();
        let work = cx
            .background_executor()
            .spawn(async move { file.review(&read) });
        cx.spawn_in(w, async move |view, cx| {
            let result = work.await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let _ = view.update_in(cx, |view, w, cx| {
                view.reading = None;
                match result {
                    Ok(Some(review))
                        if view.state.as_ref().is_some_and(|state| {
                            let reviewed = review.conflict();
                            state.conflicts.iter().any(|file| {
                                file.path() == reviewed.path() && file.stages() == reviewed.stages()
                            })
                        }) =>
                    {
                        view.load_preview(review, w, cx);
                        view.preview_error = None;
                        if let Some(choice) = choice {
                            view.choice = choice;
                            view.source = Source::Result;
                        }
                    }
                    Ok(_) => view.preview_error = Some(WriteError::Stale),
                    Err(error) => view.preview_error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn load_preview(&mut self, review: ConflictReview, w: &mut Window, cx: &mut Context<Self>) {
        let path = review.conflict().path();
        let same_file = self.selected.as_deref() == Some(path);
        let keep_view = same_file && self.preview.is_some();
        if !keep_view {
            self.selected = Some(path.to_owned());
            self.source = Source::Result;
        }
        let (text, executable) = match review.worktree() {
            ConflictFile::File { bytes, executable } => (plain_text(bytes), *executable),
            ConflictFile::Missing => STAGES
                .iter()
                .find_map(|&stage| {
                    let entry = review.conflict().stages().get(stage)?;
                    let ConflictMode::File { executable } = entry.mode else {
                        return None;
                    };
                    Some((Some(""), executable))
                })
                .unwrap_or((None, false)),
            _ => (None, false),
        };
        let mut text_sides = [false; 3];
        for (i, stage) in STAGES.into_iter().enumerate() {
            let text = review.blob(stage).and_then(plain_text);
            text_sides[i] = text.is_some();
            set_review_text(
                &self.versions[i],
                path,
                text.unwrap_or_default(),
                keep_view,
                w,
                cx,
            );
        }
        let initial = SharedString::from(text.unwrap_or_default());
        let draft = self.drafts.get(review.conflict().path());
        self.choice = draft.map_or(Choice::Edit, |draft| draft.choice);
        let result = draft.map_or(&initial, |draft| &draft.text);
        set_review_text(&self.editor, path, result.as_str(), keep_view, w, cx);
        let editable = text.is_some();
        self.preview = Some(Preview {
            review: Arc::new(review),
            initial,
            editable,
            executable,
            text_sides,
        });
    }

    fn plan_start(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let value = self.target.read(cx).value();
        let target = match &self.native_target {
            Some((native, shown)) if shown == &value => native.clone(),
            _ => OsString::from(value.trim()),
        };
        if target.is_empty() {
            self.notice = Some(Notice::Invalid("git_target_required"));
            cx.notify();
            return;
        }
        let mainline = self.mainline.read(cx).value();
        let mainline = if matches!(
            self.action,
            HistoryAction::CherryPick | HistoryAction::Revert
        ) && !mainline.trim().is_empty()
        {
            let Ok(mainline) = mainline.trim().parse::<NonZeroU32>() else {
                self.notice = Some(Notice::Invalid("git_invalid_mainline"));
                cx.notify();
                return;
            };
            Some(mainline)
        } else {
            None
        };
        let action = self.action;
        self.prepare(
            Command::Start(action),
            Some(target.to_string_lossy().into_owned()),
            move |tree| tree.prepare_operation(action.request(target, mainline)),
            w,
            cx,
        );
    }

    fn plan_abort(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(operation) = self.state.as_ref().and_then(|state| state.operation) {
            self.prepare(
                Command::Abort(operation.kind),
                None,
                |tree| tree.prepare_recovery(RecoveryAction::Abort),
                w,
                cx,
            );
        }
    }

    fn plan_bisect(
        &mut self,
        action: Option<BisectAction>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running() || self.loading.is_some() || self.load_error.is_some() {
            return;
        }
        let Some(state) = &self.state else { return };
        if state.operation.is_some() || !state.conflicts.is_empty() {
            return;
        }
        let reviewed = state.bisect.clone();
        if action.is_some() != reviewed.is_some() {
            return;
        }
        let label = match (&reviewed, action) {
            (Some(session), Some(action)) => bisect_action_key(session, action),
            _ => "git_bisect_start",
        };
        let good = self.bisect_good.read(cx).value();
        let bad = self.bisect_bad.read(cx).value();
        if action.is_none() && (good.trim().is_empty() || bad.trim().is_empty()) {
            self.notice = Some(Notice::Invalid("git_bisect_boundaries_required"));
            cx.notify();
            return;
        }
        let tree = self.tree.clone();
        let session = reviewed.clone();
        self.begin("git_preparing", cx);
        let task = cx.background_executor().spawn(async move {
            match (session, action) {
                (Some(session), Some(action)) => tree.prepare_bisect_action(&session, action),
                _ => tree.prepare_bisect_start(OsStr::new(good.trim()), OsStr::new(bad.trim())),
            }
        });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.running = None;
                let plan = match result {
                    Ok(plan) => plan,
                    Err(error) => {
                        this.notice = Some(Notice::Failed(error));
                        this.reload(w, cx);
                        return;
                    }
                };
                let (origin, id) = plan.origin();
                let origin = origin_label(
                    match origin {
                        BisectOrigin::Branch(branch) => Some(branch.as_os_str()),
                        BisectOrigin::Detached(_) => None,
                    },
                    Some(id),
                );
                let target = if let Some((good, bad)) = plan.boundaries() {
                    format!(
                        "{}\n{}",
                        t!("git_bisect_boundary_good", id = good),
                        t!("git_bisect_boundary_bad", id = bad)
                    )
                } else if let Some(session) = &reviewed {
                    if action == Some(BisectAction::Reset) {
                        origin.clone()
                    } else {
                        session.current.clone()
                    }
                } else {
                    return;
                };
                let path = dunce::simplified(&this.tree.root_path);
                let repo = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                let scope = t!(
                    "git_bisect_confirm_scope",
                    repo = repo,
                    path = path.display(),
                    origin = origin,
                    target = target
                );
                let owner = this.tree.clone();
                let view = cx.entity().downgrade();
                confirm_target(
                    w,
                    cx,
                    message(label),
                    scope.into_owned().into(),
                    move |w, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.tree != owner
                                || this.state.as_ref().is_none_or(|state| {
                                    state.bisect != reviewed || state.operation.is_some()
                                })
                            {
                                this.notice = Some(Notice::Failed(WriteError::Stale));
                                this.reload(w, cx);
                                return;
                            }
                            this.run(
                                label,
                                None,
                                move |queue, events| {
                                    plan.execute(queue, |progress| {
                                        let _ = events.try_send(progress);
                                    })
                                    .map(|_| None)
                                },
                                w,
                                cx,
                            );
                        });
                    },
                );
                cx.notify();
            });
        })
        .detach();
    }

    fn prepare(
        &mut self,
        command: Command,
        target: Option<String>,
        prepare: impl FnOnce(&Worktree) -> Result<PreparedOperation, GitError> + Send + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running() || self.loading.is_some() || self.load_error.is_some() {
            return;
        }
        self.begin("git_preparing", cx);
        let tree = self.tree.clone();
        let task = cx
            .background_executor()
            .spawn(async move { prepare(&tree) });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, w, cx| {
                view.running = None;
                match result {
                    Ok(operation) => {
                        let steps = operation.rebase_steps().map(<[RebaseStep]>::to_vec);
                        let interactive = steps.is_some();
                        view.plan = Some(Plan {
                            command,
                            operation,
                            target,
                            steps,
                        });
                        if !interactive {
                            view.confirm_plan(w, cx);
                        }
                    }
                    Err(error) => {
                        view.notice = Some(Notice::Failed(error.into()));
                        view.reload(w, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_plan(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        let Some(plan) = &mut self.plan else {
            return;
        };
        if let Some(steps) = &plan.steps
            && plan.operation.set_rebase_steps(steps.clone()).is_err()
        {
            self.notice = Some(Notice::Invalid("git_rebase_squash_first"));
            cx.notify();
            return;
        }
        let command = plan.command;
        let label = match command {
            Command::Abort(kind) => {
                t!("git_abort_operation", operation = message(kind_key(kind))).into_owned()
            }
            Command::Start(_) | Command::Continue => message(command.key()).to_string(),
        };
        let (branch, head) = plan.operation.origin();
        let origin = origin_label(branch.as_deref(), head);
        let target = match (plan.target.as_deref(), plan.operation.target()) {
            (Some(name), Some(id)) if name != id => format!("{name}\n{id}"),
            (_, Some(id)) => id.to_owned(),
            _ => message("git_no_commit").to_string(),
        };
        let path = dunce::simplified(&self.tree.root_path);
        let repo = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let scope = t!(
            "git_confirm_scope",
            repo = repo,
            path = path.display(),
            origin = origin,
            target = target
        )
        .into_owned();
        let help = message(command.risk());
        let view = cx.entity().downgrade();
        let width = (w.viewport_size().width - px(32.)).min(px(590.));
        let cancel_focus = cx.focus_handle().tab_stop(true);
        let initial_focus = cancel_focus.clone();
        w.open_alert_dialog(cx, move |alert, _, _| {
            let apply = view.clone();
            let cancel = view.clone();
            let escape = view.clone();
            alert
                .width(width)
                .title(
                    div()
                        .id("git-confirm-title")
                        .role(Role::Heading)
                        .aria_level(2)
                        .aria_label(label.clone())
                        .child(label.clone()),
                )
                .description(
                    div()
                        .id("git-confirm-scope")
                        .role(Role::Group)
                        .aria_label(format!("{scope}\n{help}"))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(scope.clone())
                        .child(help.clone()),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("git-confirm-cancel")
                                .label(message("diff_cancel"))
                                .track_focus(&cancel_focus)
                                .on_click(move |_, w, cx| {
                                    let _ = cancel.update(cx, Self::cancel_confirmation);
                                    w.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("git-confirm-apply")
                                .label(message(command.key()))
                                .with_variant(if command.destructive() {
                                    ButtonVariant::Danger
                                } else {
                                    ButtonVariant::Primary
                                })
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = apply.update(cx, |view, cx| {
                                        if let Some(plan) = view.plan.take() {
                                            view.execute(plan, w, cx);
                                        }
                                    });
                                }),
                        ),
                )
                .on_cancel(move |_, _, cx| {
                    let _ = escape.update(cx, Self::cancel_confirmation);
                    true
                })
        });
        w.on_next_frame(move |w, cx| {
            if w.has_active_dialog(cx) {
                w.focus(&initial_focus, cx);
            }
        });
    }

    fn cancel_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.plan.as_ref().is_some_and(|plan| plan.steps.is_none()) {
            self.plan = None;
        }
        cx.notify();
    }

    fn execute(&mut self, plan: Plan, w: &mut Window, cx: &mut Context<Self>) {
        let key = plan.command.key();
        let tree = self.tree.clone();
        let abort = matches!(plan.command, Command::Abort(_));
        self.run(
            key,
            None,
            move |queue, events| {
                let result = plan.operation.execute(queue, |progress| {
                    let _ = events.try_send(progress);
                });
                outcome(&tree, result, abort)
            },
            w,
            cx,
        );
    }

    fn continue_operation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.prepare(
            Command::Continue,
            None,
            |tree| tree.prepare_recovery(RecoveryAction::Continue),
            w,
            cx,
        );
    }

    fn apply_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.review_unavailable() {
            return;
        }
        let Some(preview) = &self.preview else {
            return;
        };
        let result = match self.choice {
            Choice::Take(stage) => MergeResult::Take(stage),
            Choice::Delete => MergeResult::Delete,
            Choice::Edit if !preview.editable => return,
            Choice::Edit => {
                let value = self.editor.read(cx).value();
                if has_conflict_markers(&value) {
                    self.notice = Some(Notice::Invalid("git_conflict_markers"));
                    cx.notify();
                    return;
                }
                let bytes = match preview.review.worktree() {
                    ConflictFile::File { bytes, .. } if value == preview.initial => bytes.clone(),
                    _ => value.as_bytes().to_vec(),
                };
                MergeResult::Edit {
                    bytes,
                    executable: preview.executable,
                }
            }
        };
        let review = preview.review.clone();
        self.run(
            "git_apply_result",
            Some(review.conflict().path().to_owned()),
            move |queue, _| {
                review.resolve(result, queue)?;
                Ok(None)
            },
            w,
            cx,
        );
    }

    fn review_unavailable(&self) -> bool {
        self.running()
            || self.loading.is_some()
            || self.load_error.is_some()
            || self.reading.is_some()
            || self.preview_error.is_some()
    }

    fn begin(&mut self, label: &'static str, cx: &mut Context<Self>) {
        self.running = Some((label, None));
        cancel(&mut self.loading);
        self.notice = None;
        cx.notify();
    }

    fn run(
        &mut self,
        label: &'static str,
        file: Option<PathBuf>,
        job: impl FnOnce(
            &RefreshQueue,
            &async_channel::Sender<Progress>,
        ) -> Result<Option<Operation>, WriteError>
        + Send
        + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running() {
            return;
        }
        self.begin(label, cx);
        let (events, progress) = async_channel::bounded(16);
        let queue = self.queue.clone();
        let work = cx
            .background_executor()
            .spawn(async move { job(&queue, &events) });
        cx.spawn_in(w, async move |view, cx| {
            while let Ok(progress) = progress.recv().await {
                if view
                    .update(cx, |view, cx| {
                        view.running = Some((label, Some(progress)));
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
            let result = work.await;
            let _ = view.update_in(cx, |view, w, cx| {
                view.running = None;
                view.notice = Some(match result {
                    Ok(operation) => {
                        if let Some(path) = file {
                            view.drafts.remove(&path);
                            view.resolved.insert(path);
                            view.preview = None;
                            view.selected = None;
                            view.preview_error = None;
                        }
                        if operation.is_some() {
                            Notice::Paused(label)
                        } else {
                            Notice::Done(label)
                        }
                    }
                    Err(error) => {
                        if file.is_some() && matches!(error, WriteError::Stale) {
                            view.preview_error = Some(WriteError::Stale);
                        }
                        Notice::Failed(error)
                    }
                });
                view.reload(w, cx);
            });
        })
        .detach();
    }
}

fn set_review_text(
    editor: &Entity<EditorState>,
    path: &Path,
    text: &str,
    keep_view: bool,
    w: &mut Window,
    cx: &mut Context<OperationsView>,
) {
    if keep_view && editor.read(cx).value().as_str() == text {
        return;
    }
    editor.update(cx, |editor, cx| {
        let scroll = editor.scroll_offset();
        super::preview::set_editor_language(editor, Some(path), cx);
        editor.set_value(text, w, cx);
        if keep_view {
            editor.set_scroll_offset(scroll, cx);
        }
    });
}

fn request(active: &mut Option<Arc<AtomicBool>>) -> Arc<AtomicBool> {
    cancel(active);
    let flag = Arc::new(AtomicBool::new(false));
    *active = Some(flag.clone());
    flag
}

fn cancel(active: &mut Option<Arc<AtomicBool>>) {
    if let Some(flag) = active.take() {
        flag.store(true, Ordering::Relaxed);
    }
}

fn outcome(
    tree: &Worktree,
    result: Result<Option<Operation>, WriteError>,
    abort: bool,
) -> Result<Option<Operation>, WriteError> {
    if !abort
        && matches!(&result, Err(WriteError::Git(GitError::Exit { .. })))
        && let Ok(Some(operation)) = tree.operation()
        && operation.conflicts > 0
    {
        return Ok(Some(operation));
    }
    result
}

fn plain_text(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        None
    } else {
        std::str::from_utf8(bytes).ok()
    }
}

fn has_conflict_markers(text: &str) -> bool {
    text.lines().any(|line| {
        let bytes = line.as_bytes();
        let Some(&byte @ (b'<' | b'>')) = bytes.first() else {
            return false;
        };
        let width = bytes.iter().take_while(|&&ch| ch == byte).count();
        width >= 3 && bytes.get(width) == Some(&b' ')
    })
}

fn origin_label(branch: Option<&std::ffi::OsStr>, head: Option<&str>) -> String {
    let branch = branch
        .map(|name| {
            let name = name.to_string_lossy();
            name.strip_prefix("refs/heads/").unwrap_or(&name).to_owned()
        })
        .unwrap_or_else(|| message("detached").to_string());
    format!("{branch}  {}", head.unwrap_or(&message("git_no_commit")))
}

fn bisect_action_key(session: &BisectSession, action: BisectAction) -> &'static str {
    match action {
        BisectAction::Good => "git_bisect_mark_good",
        BisectAction::Bad => "git_bisect_mark_bad",
        BisectAction::Skip => "git_bisect_skip",
        BisectAction::Reset
            if matches!(
                session.phase,
                BisectPhase::FirstBad(_) | BisectPhase::Ambiguous(_)
            ) =>
        {
            "git_bisect_finish"
        }
        BisectAction::Reset => "git_bisect_cancel",
    }
}

fn reset_risk(mode: ResetMode) -> &'static str {
    match mode {
        ResetMode::Soft => "git_reset_soft_risk",
        ResetMode::Mixed => "git_reset_mixed_risk",
        ResetMode::Hard => "git_reset_hard_risk",
    }
}

fn kind_key(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::Merge => "git_merge",
        OperationKind::Rebase => "git_rebase",
        OperationKind::CherryPick => "git_cherry_pick",
        OperationKind::Revert => "git_revert",
        OperationKind::ApplyMailbox => "git_mailbox",
        OperationKind::Bisect => "git_bisect",
        OperationKind::Unknown => "git_unknown_operation",
    }
}

#[cfg(test)]
mod tests {
    use super::has_conflict_markers;

    #[test]
    fn detects_git_conflict_boundaries_in_edited_results() {
        assert!(has_conflict_markers("base\n<<<<<<< HEAD\nnew"));
        assert!(has_conflict_markers("new\n>>> topic\n"));
        assert!(!has_conflict_markers(
            "An underlined heading\n=======\n> quote\n"
        ));
    }
}
