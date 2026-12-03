use super::*;
use crate::{
    git::{
        Mode,
        maintenance::{
            MaintenanceBlock, MaintenanceOutcome, MaintenancePhase, MaintenanceState,
            MaintenanceTask, MaintenanceWorktree,
        },
    },
    ui::LatestGitRead,
};
use gpui_kit::component::WindowExt;

impl Organization {
    pub(super) fn maintenance_button(&self, w: &mut Window, cx: &mut Context<Self>) -> Button {
        let focus = w
            .use_keyed_state("organize-maintenance-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        Button::new("organize-maintenance")
            .outline()
            .label(message("maintenance_title"))
            .track_focus(&focus)
            .disabled(self.running || self.loading || self.load_error.is_some())
            .on_click(cx.listener(move |this, _, w, cx| {
                w.focus(&focus, cx);
                MaintenanceView::open(
                    cx.entity().downgrade(),
                    this.tree.clone(),
                    this.queue.clone(),
                    w,
                    cx,
                );
            }))
    }
}

struct MaintenanceView {
    owner: WeakEntity<Organization>,
    tree: Worktree,
    queue: RefreshQueue,
    read: LatestGitRead,
    state: Option<Arc<MaintenanceState>>,
    read_error: Option<GitError>,
    active: Option<(MaintenanceTask, MaintenancePhase)>,
    reports: [Option<(MaintenancePhase, Result<MaintenanceOutcome, WriteError>)>; 3],
    task_focus: [FocusHandle; 3],
    scope_focus: FocusHandle,
    scope_scroll: ScrollHandle,
    refresh_focus: FocusHandle,
    close_focus: FocusHandle,
}

impl MaintenanceView {
    fn open(
        owner: WeakEntity<Organization>,
        tree: Worktree,
        queue: RefreshQueue,
        w: &mut Window,
        cx: &mut App,
    ) {
        let view = cx.new(|cx| Self {
            owner,
            tree,
            queue,
            read: LatestGitRead::default(),
            state: None,
            read_error: None,
            active: None,
            reports: Default::default(),
            task_focus: std::array::from_fn(|_| cx.focus_handle()),
            scope_focus: cx.focus_handle().tab_stop(true),
            scope_scroll: ScrollHandle::new(),
            refresh_focus: cx.focus_handle(),
            close_focus: cx.focus_handle(),
        });
        let focus = view.update(cx, |this, cx| {
            for (index, focus) in this.task_focus.iter().enumerate() {
                cx.on_focus(focus, w, move |this, _, cx| {
                    // The shared directory and registered worktrees occupy the first item.
                    this.scope_scroll.scroll_to_item(index + 1);
                    cx.notify();
                })
                .detach();
            }
            this.reload(cx);
            this.close_focus.clone()
        });
        w.open_dialog(cx, move |dialog, _, _| {
            let closing = view.clone();
            let confirming = view.clone();
            dialog
                .title(message("maintenance_title"))
                .width(px(620.))
                .close_button(false)
                .overlay_closable(false)
                .on_ok(move |_, w, cx| {
                    confirming.update(cx, |this, cx| this.activate_focused(w, cx))
                })
                .on_cancel(move |_, _, cx| closing.update(cx, |this, _| this.cancel_read()))
                .child(view.clone())
        });
        w.on_next_frame(move |w, cx| w.focus(&focus, cx));
    }

    fn cancel_read(&mut self) -> bool {
        if self.active.is_some() {
            return false;
        }
        self.read.cancel();
        true
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let request = self.read.start();
        let cancel = request.clone();
        let tree = self.tree.clone();
        self.read_error = None;
        let job = cx.background_executor().spawn(async move {
            MaintenanceState::read(&tree, Mode::OfflineBackgroundRead(&cancel))
        });
        cx.spawn(async move |view, cx| {
            let result = job.await;
            let _ = view.update(cx, |this, cx| {
                if !this.read.finish(&request) {
                    return;
                }
                match result {
                    Ok(state) => this.state = Some(Arc::new(state)),
                    Err(error) => this.read_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn ready(&self) -> bool {
        !self.read.pending() && self.active.is_none() && self.read_error.is_none()
    }

    fn activate_focused(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.close_focus.is_focused(w) {
            return self.cancel_read();
        }
        if self.refresh_focus.is_focused(w) && self.active.is_none() && !self.read.pending() {
            self.reload(cx);
        }
        if let Some(index) = self.task_focus.iter().position(|focus| focus.is_focused(w)) {
            self.confirm(index, w, cx);
        }
        false
    }

    fn confirm(&self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let task = MaintenanceTask::ALL[index];
        let Some(state) = self
            .state
            .as_ref()
            .filter(|state| self.ready() && state.blocker(task).is_none())
        else {
            return;
        };
        let state = state.clone();
        let (name, effect) = task_text(task);
        let worktrees = state
            .worktrees()
            .iter()
            .map(worktree_text)
            .collect::<Vec<_>>()
            .join("\n");
        let scope = format!(
            "{}\n{}\n\n{}\n{worktrees}\n\n{}\n{}",
            message("maintenance_repository"),
            dunce::simplified(state.shared_git_dir()).display(),
            message("maintenance_worktrees"),
            message(effect),
            message("maintenance_preservation"),
        );
        let view = cx.entity().downgrade();
        w.focus(&self.task_focus[index], cx);
        confirm_target(w, cx, message(name), scope.into(), move |w, cx| {
            let _ = view.update(cx, |this, cx| this.run(index, state, w, cx));
        });
    }

    fn run(
        &mut self,
        index: usize,
        state: Arc<MaintenanceState>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ready()
            || !self
                .state
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &state))
        {
            return;
        }
        let acquired = self.owner.update(cx, |owner, cx| {
            if owner.running || owner.tree != self.tree {
                return false;
            }
            owner.running = true;
            cx.notify();
            true
        });
        if acquired.ok() != Some(true) {
            self.reports[index] = Some((
                MaintenancePhase::Checking,
                Ok(MaintenanceOutcome::Busy(MaintenanceBlock::AppWrite)),
            ));
            cx.notify();
            return;
        }

        let task = MaintenanceTask::ALL[index];
        self.active = Some((task, MaintenancePhase::Checking));
        self.reports[index] = None;
        let queue = self.queue.clone();
        let owner = self.owner.clone();
        let (sender, phases) = async_channel::bounded(3);
        let job = cx.background_executor().spawn(async move {
            state.apply(task, &queue, move |phase| {
                let _ = sender.try_send(phase);
            })
        });
        cx.spawn(async move |view, cx| {
            let mut last = MaintenancePhase::Checking;
            while let Ok(phase) = phases.recv().await {
                last = phase;
                let _ = view.update(cx, |this, cx| {
                    this.active = Some((task, phase));
                    cx.notify();
                });
            }
            let report = job.await;
            let _ = owner.update(cx, |owner, cx| {
                owner.running = false;
                owner.reload(cx);
            });
            let _ = view.update(cx, |this, cx| {
                this.active = None;
                this.reports[index] = Some((last, report));
                this.reload(cx);
            });
        })
        .detach();
        let focus = self.scope_focus.clone();
        w.on_next_frame(move |w, cx| w.focus(&focus, cx));
        cx.notify();
    }

    fn scroll_scope(&self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if !self.scope_focus.is_focused(w) {
            return;
        }
        let offset = self.scope_scroll.offset();
        let page = self.scope_scroll.bounds().size.height;
        let bottom = -self.scope_scroll.max_offset().y;
        let next = match event.keystroke.key.as_str() {
            "up" => offset.y + px(24.),
            "down" => offset.y - px(24.),
            "pageup" => offset.y + page,
            "pagedown" => offset.y - page,
            "home" => px(0.),
            "end" => bottom,
            _ => return,
        };
        self.scope_scroll
            .set_offset(point(offset.x, next.clamp(bottom, px(0.))));
        w.refresh();
        cx.stop_propagation();
    }
}

impl Render for MaintenanceView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let progress = self
            .active
            .map(|(_, phase)| phase_text(phase))
            .or_else(|| self.read.pending().then(|| message("maintenance_reading")));
        let notice = self.read_error.as_ref().map(|error| {
            (
                Role::Alert,
                format!("{}\n{error}", message("maintenance_read_failed")).into(),
            )
        });
        let state = self.state.as_deref();
        let repository_block = state.and_then(MaintenanceState::repository_blocker);
        let path: SharedString = dunce::simplified(&self.tree.common_git_dir)
            .display()
            .to_string()
            .into();
        let mut scope = div()
            .id("maintenance-repository-scope")
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading(
                "maintenance-repository-heading",
                "maintenance_repository",
            ))
            .child(
                Label::new(path)
                    .id("maintenance-repository-path")
                    .text_size(px(13.))
                    .text_color(cx.theme().muted_foreground),
            )
            .when_some(repository_block, |scope, block| {
                scope.child(operation_feedback(
                    "maintenance-repository-block",
                    Role::Status,
                    block_text(block),
                    false,
                    cx,
                ))
            })
            .when_some(notice, |scope, (role, text)| {
                scope.child(operation_feedback(
                    "maintenance-read-error",
                    role,
                    text,
                    false,
                    cx,
                ))
            });
        if let Some(state) = state {
            scope = scope.child(
                div()
                    .id("maintenance-worktrees")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(heading(
                        "maintenance-worktrees-heading",
                        "maintenance_worktrees",
                    ))
                    .children(state.worktrees().iter().map(|entry| {
                        let key = ElementId::Path(entry.path.clone().into());
                        Label::new(worktree_text(entry)).id(key).text_size(px(13.))
                    })),
            );
        }
        let ring = cx.theme().ring;
        let mut body = div()
            .id("maintenance-body")
            .role(Role::Group)
            .aria_label(message("maintenance_scope"))
            .when_some(progress.clone(), |body, stage| body.aria_description(stage))
            .track_focus(&self.scope_focus)
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_3()
            .border_2()
            .border_color(transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .overflow_y_scroll()
            .track_scroll(&self.scope_scroll)
            .on_key_down(cx.listener(|this, event, w, cx| this.scroll_scope(event, w, cx)))
            .child(scope);
        for (index, task) in MaintenanceTask::ALL.into_iter().enumerate() {
            let (name, effect) = task_text(task);
            let blocker = state.and_then(|state| state.blocker(task));
            let active = self.active.filter(|(active, _)| *active == task);
            let report = self.reports[index]
                .as_ref()
                .map(|(phase, result)| report_text(*phase, result));
            body = body.child(
                div()
                    .id(name)
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        row()
                            .gap_3()
                            .child(
                                Button::new("maintenance-run")
                                    .outline()
                                    .label(message(name))
                                    .track_focus(&self.task_focus[index])
                                    .loading(active.is_some())
                                    .disabled(!self.ready() || state.is_none() || blocker.is_some())
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        this.confirm(index, w, cx)
                                    })),
                            )
                            .child(
                                Label::new(message(effect))
                                    .id(effect)
                                    .min_w(px(220.))
                                    .flex_1()
                                    .text_size(px(13.))
                                    .text_color(cx.theme().muted_foreground),
                            ),
                    )
                    .when_some(
                        blocker.filter(|_| repository_block.is_none()),
                        |row, block| {
                            row.child(operation_feedback(
                                "maintenance-task-block",
                                Role::Status,
                                block_text(block),
                                false,
                                cx,
                            ))
                        },
                    )
                    .when_some(report, |row, (role, text)| {
                        row.child(operation_feedback(
                            "maintenance-task-result",
                            role,
                            text,
                            false,
                            cx,
                        ))
                    }),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .max_h((w.viewport_size().height - px(180.)).max(px(160.)))
            .child(body.vertical_scrollbar(&self.scope_scroll))
            .child(panel_feedback(progress, None))
            .child(
                row()
                    .justify_end()
                    .child(
                        Button::new("maintenance-refresh")
                            .outline()
                            .label(message("refresh"))
                            .track_focus(&self.refresh_focus)
                            .disabled(self.active.is_some() || self.read.pending())
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    )
                    .child(
                        Button::new("maintenance-close")
                            .label(message("files_close"))
                            .track_focus(&self.close_focus)
                            .disabled(self.active.is_some())
                            .on_click(cx.listener(|this, _, w, cx| {
                                if this.cancel_read() {
                                    w.close_dialog(cx);
                                }
                            })),
                    ),
            )
    }
}

fn worktree_text(entry: &MaintenanceWorktree) -> String {
    let mut text = dunce::simplified(&entry.path).display().to_string();
    for (applies, label) in [
        (entry.bare, "maintenance_bare"),
        (entry.locked, "organize_worktree_locked"),
        (entry.prunable, "maintenance_prunable"),
    ] {
        if applies {
            text.push_str(" · ");
            text.push_str(&message(label));
        }
    }
    text
}

fn task_text(task: MaintenanceTask) -> (&'static str, &'static str) {
    match task {
        MaintenanceTask::CommitGraph => (
            "maintenance_commit_graph",
            "maintenance_commit_graph_effect",
        ),
        MaintenanceTask::PackRefs => ("maintenance_pack_refs", "maintenance_pack_refs_effect"),
        MaintenanceTask::LooseObjects => (
            "maintenance_loose_objects",
            "maintenance_loose_objects_effect",
        ),
    }
}

fn phase_text(phase: MaintenancePhase) -> SharedString {
    message(match phase {
        MaintenancePhase::Checking => "maintenance_checking",
        MaintenancePhase::Running => "maintenance_running",
        MaintenancePhase::Verifying => "maintenance_verifying",
    })
}

fn report_text(
    phase: MaintenancePhase,
    result: &Result<MaintenanceOutcome, WriteError>,
) -> (Role, SharedString) {
    match result {
        Ok(MaintenanceOutcome::Completed) => (Role::Status, message("maintenance_done")),
        Ok(MaintenanceOutcome::Busy(block)) => (Role::Status, block_text(block)),
        Ok(MaintenanceOutcome::Unavailable(block)) => (Role::Alert, block_text(block)),
        Err(WriteError::Stale) => (Role::Alert, message("maintenance_stale")),
        Err(error) => {
            let label = message(if phase == MaintenancePhase::Verifying {
                "maintenance_verify_failed"
            } else {
                "maintenance_failed"
            });
            (Role::Alert, format!("{label}\n{error}").into())
        }
    }
}

fn block_text(block: &MaintenanceBlock) -> SharedString {
    let (key, path) = match block {
        MaintenanceBlock::AppWrite => ("maintenance_busy_app", None),
        MaintenanceBlock::Operation(path) => ("maintenance_busy_operation", Some(path)),
        MaintenanceBlock::GitLock(path) => ("maintenance_busy_lock", Some(path)),
        MaintenanceBlock::UnavailableWorktree(path) => {
            ("maintenance_unavailable_worktree", Some(path))
        }
        MaintenanceBlock::SharedObjects(path) => ("maintenance_shared_objects", Some(path)),
        MaintenanceBlock::Alternates(path) => ("maintenance_alternate_objects", Some(path)),
        MaintenanceBlock::CommitGraphDisabled => ("maintenance_graph_disabled", None),
        MaintenanceBlock::CommitGraphIncompatible => ("maintenance_graph_incompatible", None),
    };
    let label = message(key);
    match path {
        Some(path) => format!("{label}\n{}", dunce::simplified(path).display()).into(),
        None => label,
    }
}
