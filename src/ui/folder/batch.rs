use super::*;
use crate::git::{
    Progress,
    history::ACTIVITY_LIMIT,
    refs::{BatchAction, BatchBranch, BatchGroup, BatchJob, BatchSkip, UpstreamIssue},
    repository::WriteError,
};
use gpui_kit::{
    base::Toolbar,
    component::{
        Disableable, h_flex, progress::Progress as ProgressBar, scroll::ScrollableElement,
        tooltip::Tooltip,
    },
};
use std::collections::{BTreeMap, VecDeque};

impl BatchAction {
    pub(super) const ALL: [Self; 3] = [Self::Fetch, Self::Pull, Self::Push];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Fetch => "Fetch",
            Self::Pull => "Pull",
            Self::Push => "Push",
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

enum State {
    Ready(BatchJob),
    Skipped(BatchSkip),
    Running(Option<Progress>),
    Done,
    Failed(Arc<WriteError>),
    Stopped,
}

struct Item {
    trees: Vec<Worktree>,
    remote: Option<OsString>,
    branch: Option<BatchBranch>,
    state: State,
}

impl From<BatchGroup> for Item {
    fn from(group: BatchGroup) -> Self {
        Self {
            trees: group.trees,
            remote: group.remote,
            branch: group.branch,
            state: match group.job {
                Ok(job) => State::Ready(job),
                Err(reason) => State::Skipped(reason),
            },
        }
    }
}

#[derive(Default)]
pub(super) struct Batch {
    pub visible: bool,
    action: BatchAction,
    phase: Phase,
    items: Vec<Item>,
    scroll: ScrollHandle,
}

impl Batch {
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
        self.prepare_batch(action, trees, cx);
    }

    fn prepare_batch(&mut self, action: BatchAction, trees: Vec<Worktree>, cx: &mut Context<Self>) {
        if trees.is_empty() || self.batch.running() || self.batch.preparing() {
            return;
        }
        self.batch.visible = true;
        self.batch.action = action;
        self.batch.phase = Phase::Preparing;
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
                this.batch.phase = Phase::Confirm;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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

    pub(super) fn batch_panel(&self, cx: &Context<Self>) -> Div {
        let phase = self.batch.phase;
        let action = self.batch.action;
        let some_ready = self
            .batch
            .items
            .iter()
            .any(|item| matches!(item.state, State::Ready(_)));
        let retry: Vec<_> = self
            .batch
            .items
            .iter()
            .filter(|item| matches!(item.state, State::Failed(_) | State::Stopped))
            .flat_map(|item| item.trees.iter().cloned())
            .collect();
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
        let busy = matches!(phase, Phase::Preparing | Phase::Running | Phase::Stopping);
        let confirming = matches!(phase, Phase::Idle | Phase::Confirm);
        let status = panel_feedback(
            busy.then(|| intro.clone()),
            (!busy && !confirming).then(|| (Role::Status, intro.clone())),
        )
        .h(px(56.))
        .px_3()
        .border_t_1()
        .border_color(cx.theme().border)
        .when(confirming, |bar| {
            bar.child(
                div()
                    .id("dashboard-batch-confirmation")
                    .role(Role::Status)
                    .aria_label(intro.clone())
                    .min_w_0()
                    .child(Label::new(intro).line_height(px(16.))),
            )
        })
        .when(phase == Phase::Confirm, |bar| {
            bar.right(
                Button::new("dashboard-batch-start")
                    .primary()
                    .label(batch_message("dashboard_batch_start", action))
                    .disabled(!some_ready)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.batch.phase == Phase::Confirm {
                            this.batch.phase = Phase::Running;
                            this.advance_batch(cx);
                        }
                    })),
            )
        })
        .when(phase == Phase::Running && some_ready, |bar| {
            bar.right(
                Button::new("dashboard-batch-stop")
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
        .when(phase == Phase::Done && !retry.is_empty(), |bar| {
            bar.right(
                Button::new("dashboard-batch-retry")
                    .icon(IconName::RefreshCw)
                    .label(message("dashboard_batch_retry"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.batch.phase == Phase::Done {
                            this.prepare_batch(action, retry.clone(), cx);
                        }
                    })),
            )
        });
        let title = batch_message("dashboard_batch_title", action);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                Toolbar::new("dashboard-batch-toolbar")
                    .aria_label(title.clone())
                    .p_3()
                    .gap_2()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Label::new(title)
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Button::new("dashboard-batch-back")
                            .icon(IconName::ArrowLeft)
                            .label(message("dashboard_back"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.batch.visible = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("dashboard-batch-queue")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.batch.scroll)
                    .flex()
                    .flex_col()
                    .p_3()
                    .gap_2()
                    .children(
                        self.batch
                            .items
                            .iter()
                            .enumerate()
                            .map(|(i, item)| self.batch_item(i, item, cx)),
                    )
                    .vertical_scrollbar(&self.batch.scroll),
            )
            .child(status)
    }

    fn batch_item(&self, i: usize, item: &Item, cx: &Context<Self>) -> impl IntoElement {
        let (key, reason) = match &item.state {
            State::Ready(_) => (
                if self.batch.running() {
                    "dashboard_batch_waiting"
                } else {
                    "dashboard_batch_ready"
                },
                None,
            ),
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
        let action = self.batch.action;
        let state = batch_message(key, action);
        let remote = item.remote.as_ref().map_or_else(
            || message("dashboard_batch_no_target").to_string(),
            |r| r.to_string_lossy().into_owned(),
        );
        let failed = matches!(item.state, State::Failed(_));
        let percent = match &item.state {
            State::Running(progress) => progress.and_then(|p| p.percent),
            _ => None,
        };
        let reason = reason.map(|reason| {
            (
                if failed { Role::Alert } else { Role::Status },
                reason.into(),
            )
        });
        div()
            .id(("batch-group", i))
            .role(Role::Group)
            .aria_label(format!("{remote} · {state}"))
            .flex()
            .flex_col()
            .gap_1()
            .flex_none()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .whitespace_normal()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(remote.clone()),
                    )
                    .child(
                        h_flex()
                            .id("batch-state")
                            .flex_none()
                            .w(relative(0.42))
                            .max_w(px(220.))
                            .justify_end()
                            .gap_2()
                            .child(
                                Label::new(state.clone())
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .when(failed, |label| {
                                        label.text_color(cx.theme().danger_foreground)
                                    })
                                    .when(matches!(item.state, State::Done), |label| {
                                        label.text_color(cx.theme().link)
                                    }),
                            )
                            .when_some(percent, |line, percent| {
                                line.child(
                                    ProgressBar::new("batch-item-progress")
                                        .value(f32::from(percent))
                                        .accessibility_label(state.clone())
                                        .xsmall()
                                        .w(px(40.))
                                        .flex_shrink_0(),
                                )
                                .child(Label::new(format!("{percent}%")).flex_shrink_0().text_xs())
                            })
                            .tooltip(move |w, cx| Tooltip::new(state.clone()).build(w, cx)),
                    ),
            )
            .when_some(item.branch.as_ref(), |row, branch| {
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
                row.child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(direction),
                )
                .when_some(branch.head.as_ref(), |row, head| {
                    let short = head.chars().take(12).collect::<String>();
                    let head = head.clone();
                    row.child(
                        div()
                            .id("batch-source-head")
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("dashboard_batch_commit", id = short).into_owned())
                            .tooltip(move |w, cx| Tooltip::new(head.clone()).build(w, cx)),
                    )
                })
            })
            .children(item.trees.iter().enumerate().map(|(j, tree)| {
                let path = dunce::simplified(&tree.root_path).display().to_string();
                div()
                    .id(("batch-path", j))
                    .min_w_0()
                    .child(
                        Label::new(path.clone())
                            .whitespace_normal()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .tooltip(move |w, cx| Tooltip::new(path.clone()).build(w, cx))
            }))
            .child(panel_feedback(None, reason))
    }
}
