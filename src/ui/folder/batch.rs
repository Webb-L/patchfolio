use super::*;
use crate::git::{
    Progress,
    credentials::{self, CredentialTarget, TransportKind},
    history::ACTIVITY_LIMIT,
    refs::{BatchAction, BatchBranch, BatchGroup, BatchJob, BatchSkip, UpstreamIssue},
    repository::WriteError,
};
use crate::ui::{
    context_menu::{attach, copy_item, target_item},
    credentials::{
        AuthCallback, CredentialsDialogOptions, CredentialsTab, open_credentials_dialog,
    },
    theme::{StatusTone, status_colors},
};
use gpui_kit::{
    base::{ToggleGroup, Toolbar},
    component::{
        Disableable, Selectable, checkbox::Checkbox, h_flex, input::Input,
        progress::Progress as ProgressBar, scroll::ScrollableElement, skeleton::Skeleton,
        spinner::Spinner, tag::Tag, tooltip::Tooltip,
    },
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

impl BatchAction {
    pub(super) const ALL: [Self; 3] = [Self::Fetch, Self::Pull, Self::Push];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Fetch => "Fetch",
            Self::Pull => "Pull",
            Self::Push => "Push",
        }
    }

    fn icon(self) -> assets::IconName {
        match self {
            Self::Fetch | Self::Pull => assets::IconName::Download,
            Self::Push => assets::IconName::Upload,
        }
    }
}

pub(super) fn batch_message(key: &'static str, action: BatchAction) -> SharedString {
    t!(key, action = action.name()).into_owned().into()
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Idle,
    Preparing,
    Confirm,
    Running,
    Stopping,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum BatchFilter {
    #[default]
    All,
    Ready,
    Running,
    Succeeded,
    Failed,
    Skipped,
    Stopped,
}

impl BatchFilter {
    const ALL: [(Self, &'static str); 7] = [
        (Self::All, "dashboard_batch_filter_all"),
        (Self::Ready, "dashboard_batch_filter_ready"),
        (Self::Running, "dashboard_batch_filter_running"),
        (Self::Succeeded, "dashboard_batch_filter_succeeded"),
        (Self::Failed, "dashboard_batch_filter_failed"),
        (Self::Skipped, "dashboard_batch_filter_skipped"),
        (Self::Stopped, "dashboard_batch_filter_stopped"),
    ];

    fn matches(self, item: &Item) -> bool {
        match self {
            Self::All => true,
            Self::Ready => matches!(item.state, State::Ready(_)),
            Self::Running => matches!(item.state, State::Running(_)),
            Self::Succeeded => matches!(item.state, State::Done),
            Self::Failed => matches!(item.state, State::Failed(_)),
            Self::Skipped => matches!(item.state, State::Skipped(_) | State::Excluded),
            Self::Stopped => matches!(item.state, State::Stopped),
        }
    }
}

enum State {
    Ready(BatchJob),
    Excluded,
    Skipped(BatchSkip),
    Running(Option<Progress>),
    Done,
    Failed(Arc<WriteError>),
    Stopped,
}

struct Item {
    trees: Vec<Worktree>,
    remote: Option<OsString>,
    target: Option<CredentialTarget>,
    branch: Option<BatchBranch>,
    selected: bool,
    expanded_details: bool,
    state: State,
}

impl From<BatchGroup> for Item {
    fn from(group: BatchGroup) -> Self {
        let runnable = group.job.is_ok();
        Self {
            trees: group.trees,
            remote: group.remote,
            target: group.target,
            branch: group.branch,
            selected: runnable,
            expanded_details: false,
            state: match group.job {
                Ok(job) => State::Ready(job),
                Err(reason) => State::Skipped(reason),
            },
        }
    }
}

impl Item {
    fn is_auth_failure(&self) -> bool {
        match &self.state {
            State::Failed(error) => match error.as_ref() {
                WriteError::Git(git_err) => {
                    credentials::is_auth_failure(git_err, self.target.as_ref())
                }
                WriteError::Stale => false,
            },
            _ => false,
        }
    }

    fn display_name(&self, members: &[Member]) -> String {
        let first = &self.trees[0];
        if let Some(member) = members.iter().find(|m| m.tree.root_path == first.root_path) {
            return member.name.clone();
        }
        let path = dunce::simplified(&first.root_path);
        path.file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }

    fn matches_search(&self, query: &str, members: &[Member]) -> bool {
        if query.is_empty() {
            return true;
        }
        if self.display_name(members).to_lowercase().contains(query) {
            return true;
        }
        if self
            .remote
            .as_ref()
            .is_some_and(|r| r.to_string_lossy().to_lowercase().contains(query))
        {
            return true;
        }
        if self
            .target
            .as_ref()
            .is_some_and(|t| t.host.to_lowercase().contains(query))
        {
            return true;
        }
        if let Some(branch) = &self.branch
            && (branch
                .local
                .to_string_lossy()
                .to_lowercase()
                .contains(query)
                || branch
                    .upstream
                    .to_string_lossy()
                    .to_lowercase()
                    .contains(query))
        {
            return true;
        }
        self.trees.iter().any(|tree| {
            dunce::simplified(&tree.root_path)
                .to_string_lossy()
                .to_lowercase()
                .contains(query)
        })
    }
}

pub(super) struct Batch {
    pub visible: bool,
    action: BatchAction,
    phase: Phase,
    items: Vec<Item>,
    filter: BatchFilter,
    search: Entity<InputState>,
    scroll: ScrollHandle,
}

impl Batch {
    pub(super) fn new(w: &mut Window, cx: &mut Context<FolderView>) -> Self {
        let search =
            cx.new(|cx| InputState::new(w, cx).placeholder(message("dashboard_batch_search")));
        cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.batch.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
        })
        .detach();
        Self {
            visible: false,
            action: BatchAction::default(),
            phase: Phase::Idle,
            items: Vec::new(),
            filter: BatchFilter::All,
            search,
            scroll: ScrollHandle::new(),
        }
    }

    pub(super) fn update_language(&mut self, w: &mut Window, cx: &mut Context<FolderView>) {
        self.search.update(cx, |input, cx| {
            input.set_placeholder(message("dashboard_batch_search"), w, cx);
        });
    }

    pub fn running(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Stopping)
    }

    pub fn preparing(&self) -> bool {
        self.phase == Phase::Preparing
    }

    pub fn has_queue(&self) -> bool {
        self.phase != Phase::Idle
    }

    fn stop_waiting(&mut self) {
        for item in &mut self.items {
            if matches!(item.state, State::Ready(_)) {
                item.state = State::Stopped;
            }
        }
    }
}

#[derive(Clone)]
pub(in crate::ui) struct BatchEvent {
    pub action: BatchAction,
    pub time: chrono::DateTime<chrono::Utc>,
    pub remote: OsString,
    pub paths: Vec<PathBuf>,
    pub result: Result<(), Arc<WriteError>>,
}

#[derive(Default)]
pub(in crate::ui) struct BatchActivity {
    pub repos: HashMap<PathBuf, BTreeMap<BatchAction, VecDeque<BatchEvent>>>,
}

impl BatchActivity {
    fn record(&mut self, action: BatchAction, item: &Item, result: Result<(), Arc<WriteError>>) {
        let entries = self
            .repos
            .entry(item.trees[0].common_git_dir.clone())
            .or_default()
            .entry(action)
            .or_default();
        entries.push_front(BatchEvent {
            action,
            time: chrono::Utc::now(),
            remote: item.remote.clone().expect("running operation has a remote"),
            paths: item
                .trees
                .iter()
                .map(|tree| tree.root_path.clone())
                .collect(),
            result,
        });
        entries.truncate(ACTIVITY_LIMIT);
    }
}

pub(super) fn failure(error: &WriteError) -> String {
    match error {
        WriteError::Stale => message("dashboard_batch_stale").to_string(),
        WriteError::Git(error) => crate::ui::repository_actions::diagnostic(error),
    }
}

struct BatchCounts {
    total: usize,
    ready: usize,
    selected_ready: usize,
    running: usize,
    succeeded: usize,
    failed: usize,
    skipped: usize,
    stopped: usize,
    auth_failed: usize,
}

impl BatchCounts {
    fn compute(items: &[Item]) -> Self {
        let mut counts = Self {
            total: items.len(),
            ready: 0,
            selected_ready: 0,
            running: 0,
            succeeded: 0,
            failed: 0,
            skipped: 0,
            stopped: 0,
            auth_failed: 0,
        };
        for item in items {
            match &item.state {
                State::Ready(_) => {
                    counts.ready += 1;
                    if item.selected {
                        counts.selected_ready += 1;
                    }
                }
                State::Running(_) => counts.running += 1,
                State::Done => counts.succeeded += 1,
                State::Failed(_) => {
                    counts.failed += 1;
                    if item.is_auth_failure() {
                        counts.auth_failed += 1;
                    }
                }
                State::Skipped(_) | State::Excluded => counts.skipped += 1,
                State::Stopped => counts.stopped += 1,
            }
        }
        counts
    }

    fn count_for(&self, filter: BatchFilter) -> usize {
        match filter {
            BatchFilter::All => self.total,
            BatchFilter::Ready => self.ready,
            BatchFilter::Running => self.running,
            BatchFilter::Succeeded => self.succeeded,
            BatchFilter::Failed => self.failed,
            BatchFilter::Skipped => self.skipped,
            BatchFilter::Stopped => self.stopped,
        }
    }

    fn processed(&self) -> usize {
        self.succeeded + self.failed + self.stopped
    }

    fn active_total(&self) -> usize {
        self.ready + self.running + self.succeeded + self.failed + self.stopped
    }
}

fn split_reason(reason: &str) -> (&str, Option<&str>) {
    match reason.split_once('\n') {
        Some((first, rest)) if !rest.trim().is_empty() => (first, Some(rest.trim())),
        _ => (reason, None),
    }
}

impl FolderView {
    pub(super) fn prepare_selected_batch(&mut self, action: BatchAction, cx: &mut Context<Self>) {
        let trees = self
            .overview
            .selected
            .iter()
            .filter_map(|&i| {
                self.members
                    .get(i)
                    .filter(|m| m.present)
                    .map(|m| m.tree.clone())
            })
            .collect();
        self.prepare_batch(action, trees, false, cx);
    }

    fn prepare_batch(
        &mut self,
        action: BatchAction,
        trees: Vec<Worktree>,
        auto_start: bool,
        cx: &mut Context<Self>,
    ) {
        if trees.is_empty() || self.batch.running() || self.batch.preparing() {
            return;
        }
        self.batch.visible = true;
        self.batch.action = action;
        self.batch.phase = Phase::Preparing;
        self.batch.filter = BatchFilter::All;
        self.batch.items.clear();
        self.batch.scroll.set_offset(point(px(0.), px(0.)));
        let cancel = self.stop.clone();
        let task = cx
            .background_executor()
            .spawn(async move { BatchJob::plan(action, trees, &cancel) });
        cx.spawn(async move |view, cx| {
            let groups = task.await;
            let _ = view.update(cx, |this, cx| {
                this.batch.items = groups.into_iter().map(Item::from).collect();
                let has_ready = this
                    .batch
                    .items
                    .iter()
                    .any(|item| matches!(item.state, State::Ready(_)));
                if auto_start && has_ready {
                    this.batch.phase = Phase::Running;
                    this.advance_batch(cx);
                } else {
                    this.batch.phase = Phase::Confirm;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn start_confirmed_batch(&mut self, cx: &mut Context<Self>) {
        if self.batch.phase != Phase::Confirm {
            return;
        }
        let mut any_selected = false;
        for item in &mut self.batch.items {
            if matches!(item.state, State::Ready(_)) {
                if item.selected {
                    any_selected = true;
                } else {
                    item.state = State::Excluded;
                }
            }
        }
        if !any_selected {
            return;
        }
        self.batch.phase = Phase::Running;
        self.advance_batch(cx);
    }

    fn advance_batch(&mut self, cx: &mut Context<Self>) {
        if self.batch.phase == Phase::Stopping {
            self.batch.stop_waiting();
        }
        let Some((i, item)) = self
            .batch
            .items
            .iter_mut()
            .enumerate()
            .find(|(_, item)| matches!(item.state, State::Ready(_)))
        else {
            self.batch.phase = Phase::Done;
            cx.notify();
            return;
        };
        let State::Ready(job) = std::mem::replace(&mut item.state, State::Running(None)) else {
            unreachable!("ready queue item");
        };
        let queue = self.queue.clone();
        let action = self.batch.action;
        let (send, events) = async_channel::bounded(1);
        let task = cx.background_executor().spawn(async move {
            job.apply(&queue, |progress| {
                let _ = send.try_send(progress);
            })
        });
        cx.spawn(async move |view, cx| {
            while let Ok(progress) = events.recv().await {
                let _ = view.update(cx, |this, cx| {
                    this.batch.items[i].state = State::Running(Some(progress));
                    cx.notify();
                });
            }
            let result = task.await.map_err(Arc::new);
            let _ = view.update(cx, |this, cx| {
                let item = &mut this.batch.items[i];
                this.batch_activity.update(cx, |activity, _| {
                    activity.record(action, item, result.clone());
                });
                item.state = match result {
                    Ok(()) => State::Done,
                    Err(error) => State::Failed(error),
                };
                this.advance_batch(cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn open_batch_credentials(
        &self,
        prefill_target: Option<CredentialTarget>,
        retry_trees: Option<Vec<Worktree>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial_tab = match prefill_target.as_ref().map(|t| t.transport) {
            Some(TransportKind::Ssh) => CredentialsTab::Ssh,
            _ => CredentialsTab::Https,
        };
        let suggested_targets: Vec<_> = self
            .batch
            .items
            .iter()
            .filter_map(|item| item.target.clone())
            .collect();
        let action = self.batch.action;
        let owner = cx.weak_entity();
        let auto_retry = retry_trees.as_ref().is_some_and(|t| !t.is_empty());
        let on_authenticated =
            retry_trees
                .filter(|trees| !trees.is_empty())
                .map(|trees| -> AuthCallback {
                    Rc::new(move |_, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            if this.batch.phase == Phase::Done {
                                this.prepare_batch(action, trees.clone(), true, cx);
                            } else {
                                cx.notify();
                            }
                        });
                    })
                });
        let workspace_roots: Vec<PathBuf> = self
            .batch
            .items
            .iter()
            .filter_map(|item| item.trees.first())
            .map(|tree| tree.root_path.clone())
            .collect();
        let cwd = workspace_roots
            .first()
            .cloned()
            .or_else(|| Some(self.root.clone()));
        open_credentials_dialog(
            CredentialsDialogOptions {
                initial_tab,
                cwd,
                workspace_roots,
                prefill_target,
                suggested_targets,
                auto_retry_on_sign_in: auto_retry,
                on_authenticated,
            },
            w,
            cx,
        );
    }

    pub(super) fn batch_panel(&self, cx: &Context<Self>) -> Div {
        let phase = self.batch.phase;
        let action = self.batch.action;
        let dark = cx.theme().mode.is_dark();
        let counts = BatchCounts::compute(&self.batch.items);

        let retry_trees: Vec<_> = self
            .batch
            .items
            .iter()
            .filter(|item| matches!(item.state, State::Failed(_) | State::Stopped))
            .flat_map(|item| item.trees.iter().cloned())
            .collect();

        let auth_failed_targets: Vec<&CredentialTarget> = self
            .batch
            .items
            .iter()
            .filter(|item| item.is_auth_failure())
            .filter_map(|item| item.target.as_ref())
            .collect();
        let unique_auth_origins: BTreeSet<String> = auth_failed_targets
            .iter()
            .map(|t| t.display_origin())
            .collect();
        let primary_auth_target = if unique_auth_origins.len() == 1 {
            auth_failed_targets.first().copied().cloned()
        } else {
            auth_failed_targets
                .iter()
                .find(|t| t.transport == TransportKind::Http)
                .copied()
                .cloned()
                .or_else(|| auth_failed_targets.first().copied().cloned())
        };

        let intro = batch_message(
            match phase {
                Phase::Idle | Phase::Confirm => match action {
                    BatchAction::Fetch => "dashboard_batch_confirm_fetch",
                    BatchAction::Pull => "dashboard_batch_confirm_pull",
                    BatchAction::Push => "dashboard_batch_confirm_push",
                },
                Phase::Preparing => "dashboard_batch_preparing",
                Phase::Running => "dashboard_batch_running",
                Phase::Stopping => "dashboard_batch_stopping",
                Phase::Done => "dashboard_batch_finished",
            },
            action,
        );

        let phase_tag = self.batch_phase_tag(phase, &counts, dark, cx);
        let title = batch_message("dashboard_batch_title", action);
        let session_accounts = credentials::session_account_count();
        let cred_label: SharedString = if session_accounts > 0 {
            format!(
                "{} ({session_accounts})",
                message("dashboard_batch_open_credentials")
            )
            .into()
        } else {
            message("dashboard_batch_open_credentials")
        };

        // Overall progress bar fraction & color (always 3px tall -> zero layout shift)
        let (progress_ratio, progress_color) = match phase {
            Phase::Running | Phase::Stopping => {
                let total = counts.active_total().max(1);
                (
                    (counts.processed() as f32 / total as f32).clamp(0.05, 1.0),
                    cx.theme().primary,
                )
            }
            Phase::Done => {
                let (_, fg, _) = if counts.failed > 0 {
                    status_colors(StatusTone::Danger, dark)
                } else if counts.succeeded > 0 {
                    status_colors(StatusTone::Success, dark)
                } else {
                    (
                        cx.theme().border,
                        cx.theme().muted_foreground,
                        cx.theme().border,
                    )
                };
                (1.0, fg)
            }
            Phase::Idle | Phase::Preparing | Phase::Confirm => (0.0, transparent_black()),
        };

        let header = div()
            .flex_none()
            .flex()
            .flex_col()
            .bg(cx.theme().muted)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Toolbar::new("dashboard-batch-toolbar")
                    .aria_label(title.clone())
                    .px_4()
                    .py_3()
                    .gap_3()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_3()
                            .min_w_0()
                            .flex_1()
                            .items_center()
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(32.))
                                    .rounded_md()
                                    .bg(cx.theme().background)
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(action.icon()).small()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .flex_1()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .id("dashboard-batch-title")
                                                    .role(Role::Heading)
                                                    .aria_level(1)
                                                    .text_size(px(17.))
                                                    .line_height(px(22.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(title),
                                            )
                                            .child(phase_tag),
                                    )
                                    .child(
                                        Label::new(intro)
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .whitespace_normal(),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_2()
                            .child({
                                let prefill = primary_auth_target.clone().or_else(|| {
                                    self.batch
                                        .items
                                        .iter()
                                        .filter_map(|item| item.target.as_ref())
                                        .find(|t| t.transport == TransportKind::Http)
                                        .cloned()
                                });
                                Button::new("dashboard-batch-credentials")
                                    .outline()
                                    .small()
                                    .icon(assets::IconName::KeyRound)
                                    .label(cred_label)
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        this.open_batch_credentials(prefill.clone(), None, w, cx);
                                    }))
                            })
                            .child(
                                Button::new("dashboard-batch-back")
                                    .ghost()
                                    .small()
                                    .icon(IconName::ArrowLeft)
                                    .label(message("dashboard_back"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.batch.visible = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(3.))
                    .bg(cx.theme().border.opacity(0.35))
                    .child(
                        div()
                            .h_full()
                            .w(relative(progress_ratio))
                            .bg(progress_color),
                    ),
            );

        // Summary & filter bar
        let filter_bar = self.batch_filter_bar(&counts, dark, cx);

        // Optional contextual auth-failure recovery banner
        let auth_banner = (counts.auth_failed > 0 && phase != Phase::Preparing).then(|| {
            let (bg, fg, border) = status_colors(StatusTone::Danger, dark);
            let single_target = (unique_auth_origins.len() == 1)
                .then(|| primary_auth_target.clone())
                .flatten();
            let banner_text: SharedString = match &single_target {
                Some(target) => t!(
                    "dashboard_batch_auth_banner",
                    count = counts.auth_failed,
                    host = target.host
                )
                .into_owned()
                .into(),
                None => t!(
                    "dashboard_batch_auth_banner_multi",
                    count = counts.auth_failed
                )
                .into_owned()
                .into(),
            };
            let button_label: SharedString = match &single_target {
                Some(target) if target.transport == TransportKind::Ssh => {
                    message("dashboard_batch_configure_ssh_retry")
                }
                Some(target) => t!("dashboard_batch_sign_in_host", host = target.host)
                    .into_owned()
                    .into(),
                None => message("dashboard_batch_sign_in_retry"),
            };
            let button_icon = match single_target.as_ref().map(|t| t.transport) {
                Some(TransportKind::Ssh) => assets::IconName::ShieldCheck,
                _ => assets::IconName::KeyRound,
            };
            let target_for_click = primary_auth_target.clone();
            let retry_for_click = (phase == Phase::Done).then(|| retry_trees.clone());
            div().flex_none().px_4().pt_3().child(
                h_flex()
                    .id("dashboard-batch-auth-banner")
                    .role(Role::Alert)
                    .aria_label(banner_text.clone())
                    .flex_wrap()
                    .justify_between()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .bg(bg)
                    .border_color(border)
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .flex_1()
                            .text_color(fg)
                            .child(Icon::new(button_icon).small().flex_shrink_0())
                            .child(
                                Label::new(banner_text)
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .whitespace_normal(),
                            ),
                    )
                    .child(
                        Button::new("dashboard-batch-auth-recover")
                            .primary()
                            .small()
                            .icon(button_icon)
                            .label(button_label)
                            .disabled(self.batch.running())
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.open_batch_credentials(
                                    target_for_click.clone(),
                                    retry_for_click.clone(),
                                    w,
                                    cx,
                                );
                            })),
                    ),
            )
        });

        // Filtered visible items
        let query = self.batch.search.read(cx).value().trim().to_lowercase();
        let visible_indices: Vec<usize> = self
            .batch
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                self.batch.filter.matches(item) && item.matches_search(&query, &self.members)
            })
            .map(|(i, _)| i)
            .collect();

        let mut list = div()
            .id("dashboard-batch-queue")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.batch.scroll)
            .flex()
            .flex_col();

        if phase == Phase::Preparing {
            list = list.children((0..4).map(|i| self.batch_skeleton_row(i, cx)));
        } else if visible_indices.is_empty() && !self.batch.items.is_empty() {
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .py_8()
                    .px_4()
                    .child(
                        Label::new(message("dashboard_batch_empty_filter"))
                            .text_sm()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        Button::new("dashboard-batch-clear-filter")
                            .outline()
                            .small()
                            .label(message("dashboard_batch_clear_filter"))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.batch.filter = BatchFilter::All;
                                this.batch
                                    .search
                                    .update(cx, |input, cx| input.set_value("", w, cx));
                                cx.notify();
                            })),
                    ),
            );
        } else {
            list = list.children(
                visible_indices
                    .into_iter()
                    .map(|i| self.batch_item(i, &self.batch.items[i], dark, cx)),
            );
        }

        let footer =
            self.batch_footer(phase, action, &counts, retry_trees, primary_auth_target, cx);

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .child(header)
            .child(filter_bar)
            .children(auth_banner)
            .child(list.vertical_scrollbar(&self.batch.scroll))
            .child(footer)
    }

    fn batch_phase_tag(
        &self,
        phase: Phase,
        counts: &BatchCounts,
        dark: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        match phase {
            Phase::Idle | Phase::Confirm => Tag::secondary()
                .small()
                .child(message("dashboard_batch_phase_confirm")),
            Phase::Preparing => Tag::secondary().small().child(
                h_flex()
                    .gap_1()
                    .child(Spinner::new().xsmall())
                    .child(message("dashboard_batch_phase_preparing")),
            ),
            Phase::Running => {
                Tag::primary()
                    .small()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Spinner::new().xsmall())
                            .child(format!(
                                "{} {}/{}",
                                message("dashboard_batch_phase_running"),
                                counts.processed(),
                                counts.active_total()
                            )),
                    )
            }
            Phase::Stopping => {
                let (bg, fg, border) = status_colors(StatusTone::Warning, dark);
                Tag::custom(bg, fg, border)
                    .small()
                    .child(message("dashboard_batch_phase_stopping"))
            }
            Phase::Done => {
                let (bg, fg, border) = if counts.failed > 0 {
                    status_colors(StatusTone::Danger, dark)
                } else if counts.succeeded > 0 {
                    status_colors(StatusTone::Success, dark)
                } else {
                    (
                        cx.theme().muted,
                        cx.theme().muted_foreground,
                        cx.theme().border,
                    )
                };
                Tag::custom(bg, fg, border)
                    .small()
                    .child(message("dashboard_batch_phase_done"))
            }
        }
    }

    fn batch_filter_bar(
        &self,
        counts: &BatchCounts,
        dark: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let mut pills = ToggleGroup::new("dashboard-batch-filters")
            .aria_label(message("dashboard_batch_filter_all"))
            .flex()
            .flex_wrap()
            .gap_1p5();

        let (_, success_fg, _) = status_colors(StatusTone::Success, dark);
        let (_, danger_fg, _) = status_colors(StatusTone::Danger, dark);
        let (_, warning_fg, _) = status_colors(StatusTone::Warning, dark);

        for (filter, key) in BatchFilter::ALL {
            let count = counts.count_for(filter);
            if filter != BatchFilter::All && count == 0 && self.batch.filter != filter {
                continue;
            }
            let selected = self.batch.filter == filter;
            let label = message(key);
            let count_color = if selected {
                None
            } else {
                match filter {
                    BatchFilter::Succeeded if count > 0 => Some(success_fg),
                    BatchFilter::Failed if count > 0 => Some(danger_fg),
                    BatchFilter::Skipped | BatchFilter::Stopped if count > 0 => Some(warning_fg),
                    _ => Some(cx.theme().muted_foreground),
                }
            };
            pills = pills.child(
                Button::new(key)
                    .xsmall()
                    .ghost()
                    .selected(selected)
                    .toggled(selected)
                    .accessibility_label(format!("{label} · {count}"))
                    .child(
                        h_flex().gap_1p5().child(Label::new(label).text_xs()).child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .when_some(count_color, |d, color| d.text_color(color))
                                .child(count.to_string()),
                        ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.batch.filter = filter;
                        this.batch.scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    })),
            );
        }

        h_flex()
            .flex_none()
            .flex_wrap()
            .justify_between()
            .gap_2()
            .px_4()
            .py_2()
            .bg(cx.theme().background)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(pills)
            .child(
                Input::new(&self.batch.search)
                    .small()
                    .prefix(Icon::new(IconName::Search).small())
                    .aria_label(message("dashboard_batch_search"))
                    .w(px(230.)),
            )
    }

    fn batch_skeleton_row(&self, i: usize, cx: &Context<Self>) -> impl IntoElement {
        div()
            .id(("batch-skeleton", i))
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .justify_between()
                    .gap_4()
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_1()
                            .child(Skeleton::new().w(px(160.)).h(px(14.)).rounded_sm())
                            .child(
                                Skeleton::new()
                                    .secondary()
                                    .w(px(120.))
                                    .h(px(14.))
                                    .rounded_sm(),
                            ),
                    )
                    .child(
                        Skeleton::new()
                            .secondary()
                            .w(px(72.))
                            .h(px(18.))
                            .rounded_sm(),
                    ),
            )
            .child(
                Skeleton::new()
                    .secondary()
                    .w(px(320.))
                    .h(px(11.))
                    .rounded_sm(),
            )
    }

    fn batch_footer(
        &self,
        phase: Phase,
        action: BatchAction,
        counts: &BatchCounts,
        retry_trees: Vec<Worktree>,
        primary_auth_target: Option<CredentialTarget>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let summary: SharedString = match phase {
            Phase::Idle | Phase::Preparing => message("dashboard_batch_preparing"),
            Phase::Confirm => t!(
                "dashboard_batch_summary_confirm",
                selected = counts.selected_ready,
                ready = counts.ready,
                skipped = counts.skipped
            )
            .into_owned()
            .into(),
            Phase::Running | Phase::Stopping => t!(
                "dashboard_batch_summary_progress",
                completed = counts.processed(),
                total = counts.active_total()
            )
            .into_owned()
            .into(),
            Phase::Done => t!(
                "dashboard_batch_summary_done",
                succeeded = counts.succeeded,
                failed = counts.failed,
                skipped = counts.skipped
            )
            .into_owned()
            .into(),
        };

        let all_ready_selected = counts.ready > 0 && counts.selected_ready == counts.ready;

        h_flex()
            .id("dashboard-batch-footer")
            .flex_none()
            .flex_wrap()
            .justify_between()
            .gap_3()
            .min_h(px(52.))
            .px_4()
            .py_2()
            .bg(cx.theme().muted)
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id("dashboard-batch-confirmation")
                    .role(Role::Status)
                    .aria_label(summary.clone())
                    .min_w_0()
                    .child(
                        Label::new(summary)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .flex_wrap()
                    .gap_2()
                    .when(phase == Phase::Confirm && counts.ready > 1, |bar| {
                        bar.child(
                            Button::new("dashboard-batch-toggle-all")
                                .ghost()
                                .small()
                                .label(message(if all_ready_selected {
                                    "dashboard_batch_deselect_all"
                                } else {
                                    "dashboard_batch_select_all_ready"
                                }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let next = !all_ready_selected;
                                    for item in &mut this.batch.items {
                                        if matches!(item.state, State::Ready(_)) {
                                            item.selected = next;
                                        }
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .when(phase == Phase::Confirm, |bar| {
                        bar.child(
                            Button::new("dashboard-batch-start")
                                .primary()
                                .small()
                                .icon(action.icon())
                                .label(
                                    t!(
                                        "dashboard_batch_start_count",
                                        action = action.name(),
                                        count = counts.selected_ready
                                    )
                                    .into_owned(),
                                )
                                .disabled(counts.selected_ready == 0)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.start_confirmed_batch(cx);
                                })),
                        )
                    })
                    .when(phase == Phase::Running && counts.ready > 0, |bar| {
                        bar.child(
                            Button::new("dashboard-batch-stop")
                                .outline()
                                .small()
                                .icon(IconName::Square)
                                .label(message("dashboard_batch_stop"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.batch.phase == Phase::Running {
                                        this.batch.phase = Phase::Stopping;
                                        this.batch.stop_waiting();
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .when(phase == Phase::Done && counts.auth_failed > 0, |bar| {
                        let prefill = primary_auth_target.clone();
                        let retry_for_auth = retry_trees.clone();
                        let is_ssh = prefill
                            .as_ref()
                            .is_some_and(|t| t.transport == TransportKind::Ssh);
                        bar.child(
                            Button::new("dashboard-batch-footer-auth")
                                .primary()
                                .small()
                                .icon(if is_ssh {
                                    assets::IconName::ShieldCheck
                                } else {
                                    assets::IconName::KeyRound
                                })
                                .label(message(if is_ssh {
                                    "dashboard_batch_configure_ssh_retry"
                                } else {
                                    "dashboard_batch_sign_in_retry"
                                }))
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.open_batch_credentials(
                                        prefill.clone(),
                                        Some(retry_for_auth.clone()),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(phase == Phase::Done && !retry_trees.is_empty(), |bar| {
                        let count = counts.failed + counts.stopped;
                        let button = Button::new("dashboard-batch-retry")
                            .small()
                            .icon(IconName::RefreshCw)
                            .label(t!("dashboard_batch_retry_count", count = count).into_owned())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.batch.phase == Phase::Done {
                                    this.prepare_batch(action, retry_trees.clone(), false, cx);
                                }
                            }));
                        bar.child(if counts.auth_failed > 0 {
                            button.outline()
                        } else {
                            button.primary()
                        })
                    })
                    .when(
                        phase == Phase::Done && counts.failed == 0 && counts.stopped == 0,
                        |bar| {
                            bar.child(
                                Button::new("dashboard-batch-done-back")
                                    .primary()
                                    .small()
                                    .icon(IconName::ArrowLeft)
                                    .label(message("dashboard_back"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.batch.visible = false;
                                        cx.notify();
                                    })),
                            )
                        },
                    ),
            )
    }

    fn batch_item(
        &self,
        i: usize,
        item: &Item,
        dark: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let action = self.batch.action;
        let muted = cx.theme().muted_foreground;
        let repo_name = item.display_name(&self.members);
        let repo_color = self
            .repository_colors
            .by_git_dir
            .get(&item.trees[0].common_git_dir)
            .copied()
            .unwrap_or(0x689fd0);
        let (key, reason) = match &item.state {
            State::Ready(_) => (
                if !item.selected {
                    "dashboard_batch_excluded"
                } else if self.batch.running() {
                    "dashboard_batch_waiting"
                } else {
                    "dashboard_batch_ready"
                },
                None,
            ),
            State::Excluded => ("dashboard_batch_excluded", None),
            State::Skipped(reason) => (
                "dashboard_batch_skipped",
                Some(match reason {
                    BatchSkip::NoUpstreamRemote => message("dashboard_batch_no_remote").to_string(),
                    BatchSkip::InvalidRemote(_) => message("dashboard_batch_invalid").to_string(),
                    BatchSkip::UnsupportedUpstream(_, issue) => message(match issue {
                        UpstreamIssue::Branch => "dashboard_batch_need_branch",
                        UpstreamIssue::NoCommit => "dashboard_batch_need_commit",
                        UpstreamIssue::MultiplePushUrls => "dashboard_batch_multiple_push_urls",
                    })
                    .to_string(),
                    BatchSkip::ConflictingConfig => message("dashboard_batch_conflict").to_string(),
                    BatchSkip::Stale => message("dashboard_batch_stale").to_string(),
                    BatchSkip::Git(error) => crate::ui::repository_actions::diagnostic(error),
                }),
            ),
            State::Running(_) => ("dashboard_batch_running_item", None),
            State::Done => ("dashboard_batch_success", None),
            State::Failed(error) => ("dashboard_batch_failed", Some(failure(error))),
            State::Stopped => ("dashboard_batch_stopped", None),
        };
        let state_label = batch_message(key, action);
        let remote = item.remote.as_ref().map_or_else(
            || message("dashboard_batch_no_target").to_string(),
            |r| r.to_string_lossy().into_owned(),
        );
        let failed = matches!(item.state, State::Failed(_));
        let auth_failed = item.is_auth_failure();
        let skipped_or_excluded = matches!(item.state, State::Skipped(_) | State::Excluded)
            || (matches!(item.state, State::Ready(_)) && !item.selected);
        let percent = match &item.state {
            State::Running(progress) => progress.and_then(|p| p.percent),
            _ => None,
        };

        // Status tag (color + icon + text per DESIGN.md)
        let status_tag: AnyElement = match &item.state {
            State::Done => {
                let (bg, fg, border) = status_colors(StatusTone::Success, dark);
                Tag::custom(bg, fg, border)
                    .small()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Icon::new(IconName::CircleCheck).xsmall())
                            .child(state_label.clone()),
                    )
                    .into_any_element()
            }
            State::Failed(_) => {
                let (bg, fg, border) = status_colors(StatusTone::Danger, dark);
                Tag::custom(bg, fg, border)
                    .small()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Icon::new(IconName::CircleX).xsmall())
                            .child(state_label.clone()),
                    )
                    .into_any_element()
            }
            State::Skipped(_) => {
                let (bg, fg, border) = status_colors(StatusTone::Warning, dark);
                Tag::custom(bg, fg, border)
                    .small()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Icon::new(IconName::Info).xsmall())
                            .child(state_label.clone()),
                    )
                    .into_any_element()
            }
            State::Stopped => {
                let (bg, fg, border) = status_colors(StatusTone::Warning, dark);
                Tag::custom(bg, fg, border)
                    .small()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Icon::new(IconName::Ban).xsmall())
                            .child(state_label.clone()),
                    )
                    .into_any_element()
            }
            State::Running(_) => Tag::primary()
                .small()
                .child(
                    h_flex()
                        .gap_1()
                        .child(Spinner::new().xsmall())
                        .child(state_label.clone()),
                )
                .into_any_element(),
            State::Ready(_) if item.selected => Tag::secondary()
                .small()
                .child(state_label.clone())
                .into_any_element(),
            State::Ready(_) | State::Excluded => {
                Tag::custom(cx.theme().background, muted, cx.theme().border)
                    .small()
                    .child(state_label.clone())
                    .into_any_element()
            }
        };

        // Branch flow / remote badge
        let route_badge: AnyElement = if let Some(branch) = item.branch.as_ref() {
            let local = branch.local.to_string_lossy();
            let upstream = branch.upstream.to_string_lossy();
            let local = local.strip_prefix("refs/heads/").unwrap_or(&local);
            let upstream = upstream.strip_prefix("refs/heads/").unwrap_or(&upstream);
            let target = format!("{remote}/{upstream}");
            let direction = if action == BatchAction::Push {
                format!("{local} → {target}")
            } else {
                format!("{target} → {local}")
            };
            let tooltip_dir = direction.clone();
            h_flex()
                .id(("batch-route", i))
                .min_w_0()
                .max_w_full()
                .gap_1()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(cx.theme().muted)
                .border_1()
                .border_color(cx.theme().border)
                .text_xs()
                .child(
                    Icon::new(assets::IconName::GitBranch)
                        .xsmall()
                        .flex_shrink_0()
                        .text_color(muted),
                )
                .child(div().min_w_0().truncate().child(direction))
                .tooltip(move |w, cx| Tooltip::new(tooltip_dir.clone()).build(w, cx))
                .into_any_element()
        } else {
            h_flex()
                .gap_1()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(cx.theme().muted)
                .text_xs()
                .text_color(muted)
                .child(remote.clone())
                .into_any_element()
        };

        let commit_pill = item
            .branch
            .as_ref()
            .and_then(|b| b.head.as_ref())
            .map(|head| {
                let short = head.chars().take(8).collect::<String>();
                let full_head = head.clone();
                let tooltip_text = t!("dashboard_batch_commit", id = full_head).into_owned();
                div()
                    .id(("batch-source-head", i))
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(cx.theme().muted)
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(muted)
                    .child(short)
                    .tooltip(move |w, cx| Tooltip::new(tooltip_text.clone()).build(w, cx))
            });

        let host_pill = item.target.as_ref().map(|target| {
            let icon = match target.transport {
                TransportKind::Http => assets::IconName::Lock,
                TransportKind::Ssh => assets::IconName::ShieldCheck,
            };
            let origin = target.display_origin();
            h_flex()
                .id(("batch-host", i))
                .gap_1()
                .text_xs()
                .text_color(muted)
                .child(Icon::new(icon).xsmall())
                .child(target.host.clone())
                .tooltip(move |w, cx| Tooltip::new(origin.clone()).build(w, cx))
        });

        let first_path = dunce::simplified(&item.trees[0].root_path)
            .display()
            .to_string();
        let all_paths: String = item
            .trees
            .iter()
            .map(|t| dunce::simplified(&t.root_path).display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let extra_worktrees = item.trees.len().saturating_sub(1);
        let member_index = self
            .members
            .iter()
            .position(|m| m.present && m.tree.root_path == item.trees[0].root_path);

        let show_checkbox =
            self.batch.phase == Phase::Confirm && matches!(item.state, State::Ready(_));
        let indent_px = if show_checkbox { px(26.) } else { px(16.) };

        let reason_block = reason.map(|full_reason| {
            let (summary_line, detail_lines) = split_reason(&full_reason);
            let summary_owned = summary_line.to_owned();
            let detail_owned = detail_lines.map(str::to_owned);
            let has_detail = detail_owned.is_some();
            let expanded = item.expanded_details;
            let row_target = item.target.clone();
            let row_trees = (self.batch.phase == Phase::Done).then(|| item.trees.clone());
            let copy_text = full_reason.clone();

            div()
                .pl(indent_px)
                .pt_1()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    h_flex()
                        .id(("batch-reason", i))
                        .role(if failed { Role::Alert } else { Role::Status })
                        .aria_label(summary_owned.clone())
                        .flex_wrap()
                        .justify_between()
                        .items_start()
                        .gap_2()
                        .child(
                            Label::new(summary_owned)
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .whitespace_normal()
                                .text_color(if failed {
                                    cx.theme().danger_foreground
                                } else {
                                    muted
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .when(auth_failed, |actions| {
                                    let is_ssh = row_target
                                        .as_ref()
                                        .is_some_and(|t| t.transport == TransportKind::Ssh);
                                    actions.child(
                                        Button::new(("batch-item-auth", i))
                                            .outline()
                                            .xsmall()
                                            .icon(if is_ssh {
                                                assets::IconName::ShieldCheck
                                            } else {
                                                assets::IconName::KeyRound
                                            })
                                            .label(message(if is_ssh {
                                                "dashboard_batch_ssh_item"
                                            } else {
                                                "dashboard_batch_sign_in_item"
                                            }))
                                            .disabled(self.batch.running())
                                            .on_click(cx.listener(move |this, _, w, cx| {
                                                this.open_batch_credentials(
                                                    row_target.clone(),
                                                    row_trees.clone(),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .when(has_detail, |actions| {
                                    actions.child(
                                        Button::new(("batch-item-details", i))
                                            .ghost()
                                            .xsmall()
                                            .icon(if expanded {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .label(message(if expanded {
                                                "dashboard_batch_details_hide"
                                            } else {
                                                "dashboard_batch_details_show"
                                            }))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(entry) = this.batch.items.get_mut(i) {
                                                    entry.expanded_details =
                                                        !entry.expanded_details;
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                }),
                        ),
                )
                .when_some(detail_owned.filter(|_| expanded), |block, detail| {
                    block.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .p_2()
                            .rounded_sm()
                            .bg(cx.theme().muted)
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(
                                Label::new(detail)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .text_color(muted)
                                    .whitespace_normal(),
                            )
                            .child(
                                h_flex().justify_end().child(
                                    Button::new(("batch-copy-diag", i))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Copy)
                                        .label(message("dashboard_batch_copy_diagnostic"))
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_text.clone(),
                                            ));
                                        }),
                                ),
                            ),
                    )
                })
        });

        let row_owner = cx.weak_entity();
        let copy_path = first_path.clone();
        let open_label: SharedString = t!("dashboard_open_changes", target = &repo_name)
            .into_owned()
            .into();
        let row = div()
            .id(("batch-group", i))
            .role(Role::Group)
            .aria_label(format!("{repo_name} · {remote} · {state_label}"))
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .px_4()
            .py_2p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .hover(|s| s.bg(cx.theme().list_hover))
            .when(skipped_or_excluded, |d| d.opacity(0.75))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x_2()
                            .gap_y_1()
                            .when(show_checkbox, |line| {
                                line.child(
                                    Checkbox::new(("batch-item-select", i))
                                        .small()
                                        .checked(item.selected)
                                        .accessibility_label(repo_name.clone())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(entry) = this.batch.items.get_mut(i) {
                                                entry.selected = !entry.selected;
                                                cx.notify();
                                            }
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(rgb(repo_color)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .max_w_full()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(repo_name),
                            )
                            .when(extra_worktrees > 0, |line| {
                                line.child(
                                    Tag::secondary().small().child(
                                        t!(
                                            "dashboard_batch_extra_worktrees",
                                            count = extra_worktrees
                                        )
                                        .into_owned(),
                                    ),
                                )
                            })
                            .child(route_badge)
                            .children(commit_pill)
                            .children(host_pill),
                    )
                    .child(
                        h_flex()
                            .id(("batch-state", i))
                            .flex_none()
                            .gap_2()
                            .when_some(percent, |line, percent| {
                                line.child(
                                    ProgressBar::new(("batch-item-progress", i))
                                        .value(f32::from(percent))
                                        .accessibility_label(state_label.clone())
                                        .xsmall()
                                        .w(px(56.))
                                        .flex_shrink_0(),
                                )
                                .child(
                                    Label::new(format!("{percent}%"))
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(muted),
                                )
                            })
                            .child(status_tag)
                            .tooltip(move |w, cx| Tooltip::new(state_label.clone()).build(w, cx)),
                    ),
            )
            .child(
                div()
                    .id(("batch-path", i))
                    .pl(indent_px)
                    .min_w_0()
                    .child(
                        Label::new(first_path)
                            .truncate()
                            .text_xs()
                            .text_color(muted),
                    )
                    .tooltip(move |w, cx| Tooltip::new(all_paths.clone()).build(w, cx)),
            )
            .children(reason_block);

        attach(row, move |mut menu, _, _| {
            menu = menu.item(copy_item(message("menu_copy_path"), copy_path.clone()));
            if let Some(member_idx) = member_index {
                menu = menu.item(target_item(
                    open_label.clone(),
                    true,
                    row_owner.clone(),
                    move |folder, w, cx| {
                        if folder
                            .members
                            .get(member_idx)
                            .is_some_and(|m| m.present && m.changes.is_some())
                        {
                            folder.batch.visible = false;
                            folder.select_scope(
                                Some(member_idx),
                                ScopeDestination::ChangesSummary,
                                w,
                                cx,
                            );
                            true
                        } else {
                            false
                        }
                    },
                ));
            }
            menu
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{BatchCounts, BatchFilter, Item, State, split_reason};
    use crate::git::{
        GitError,
        credentials::CredentialTarget,
        refs::{BatchBranch, BatchSkip},
        repository::{Worktree, WriteError},
    };
    use std::{ffi::OsString, path::PathBuf, sync::Arc};

    fn dummy_tree(name: &str) -> Worktree {
        let root = PathBuf::from(format!("/workspace/{name}"));
        let git_dir = root.join(".git");
        Worktree {
            root_path: root,
            common_git_dir: git_dir.clone(),
            git_dir,
        }
    }

    fn fake_item(name: &str, host: Option<&str>, state: State) -> Item {
        let target = host.and_then(CredentialTarget::parse);
        let selected = matches!(state, State::Ready(_));
        Item {
            trees: vec![dummy_tree(name)],
            remote: Some(OsString::from("origin")),
            target,
            branch: Some(BatchBranch {
                local: OsString::from("refs/heads/master"),
                upstream: OsString::from("refs/heads/master"),
                head: Some("daae24ea04f41234567890abcdef".to_owned()),
            }),
            selected,
            expanded_details: false,
            state,
        }
    }

    #[test]
    fn split_reason_separates_summary_and_redacted_details() {
        assert_eq!(
            split_reason("Single line reason"),
            ("Single line reason", None)
        );
        assert_eq!(
            split_reason("Auth failed.\nfatal: Authentication failed\nerror: 401"),
            (
                "Auth failed.",
                Some("fatal: Authentication failed\nerror: 401")
            )
        );
        assert_eq!(
            split_reason("Only summary\n   \n"),
            ("Only summary\n   \n", None)
        );
    }

    #[test]
    fn batch_counts_and_filters_classify_all_states_and_auth_failures() {
        let auth_err = Arc::new(WriteError::Git(GitError::Exit {
            status: std::process::ExitStatus::default(),
            diagnostic: "fatal: Authentication failed […]".to_owned(),
        }));
        let other_err = Arc::new(WriteError::Stale);
        let items = vec![
            fake_item(
                "repo-ok",
                Some("https://git.example.com/a.git"),
                State::Done,
            ),
            fake_item(
                "repo-auth",
                Some("https://git.example.com/b.git"),
                State::Failed(auth_err),
            ),
            fake_item("repo-stale", None, State::Failed(other_err)),
            fake_item(
                "repo-skip",
                None,
                State::Skipped(BatchSkip::NoUpstreamRemote),
            ),
            fake_item("repo-stop", None, State::Stopped),
            fake_item("repo-excl", None, State::Excluded),
        ];

        let counts = BatchCounts::compute(&items);
        assert_eq!(counts.total, 6);
        assert_eq!(counts.succeeded, 1);
        assert_eq!(counts.failed, 2);
        assert_eq!(counts.auth_failed, 1);
        assert_eq!(counts.skipped, 2);
        assert_eq!(counts.stopped, 1);
        assert_eq!(counts.processed(), 4);

        assert!(BatchFilter::Failed.matches(&items[1]));
        assert!(!BatchFilter::Failed.matches(&items[0]));
        assert!(BatchFilter::Skipped.matches(&items[3]));
        assert!(BatchFilter::Skipped.matches(&items[5]));
        assert!(items[1].is_auth_failure());
        assert!(!items[2].is_auth_failure());
        assert!(items[1].matches_search("git.example.com", &[]));
        assert!(items[1].matches_search("repo-auth", &[]));
        assert!(items[1].matches_search("master", &[]));
        assert!(!items[1].matches_search("nonexistent", &[]));
    }
}
