use super::*;
use crate::ui::{
    context_menu::{attach, copy_item, target_item},
    heading, panel_feedback,
    repository_actions::diagnostic,
};
use gpui_kit::base::Toolbar;
use gpui_kit::component::{
    ActiveTheme, Disableable, Selectable, Sizable,
    alert::Alert,
    form::Field,
    group_box::GroupBox,
    input::{Editor, Input},
    label::Label,
    menu::{DropdownMenu, PopupMenuItem},
    scroll::ScrollableElement,
    tab::{Tab, TabBar},
    tooltip::Tooltip,
};
use std::ops::Range;

impl Render for OperationsView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = w.viewport_size().width < px(1050.);
        let recovering = self
            .state
            .as_ref()
            .is_some_and(|state| state.operation.is_some() || !state.conflicts.is_empty());
        let path = dunce::simplified(&self.tree.root_path)
            .display()
            .to_string();
        let page = div()
            .id("git-operations-page")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .when(!recovering, |header| header.max_w(px(1040.)).mx_auto())
                            .px_5()
                            .py_3()
                            .child(heading("git-operations-heading", "git_operations"))
                            .child(
                                div()
                                    .id("git-operations-worktree")
                                    .role(Role::Group)
                                    .aria_label(path.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(path.clone())
                                    .tooltip(move |w, cx| Tooltip::new(path.clone()).build(w, cx)),
                            )
                            .child(
                                div()
                                    .id("git-operations-origin")
                                    .h(px(16.))
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .when_some(self.state.as_ref(), |line, state| {
                                        let origin = origin_label(
                                            state.worktree.branch.as_deref(),
                                            state.worktree.head.as_deref(),
                                        );
                                        line.role(Role::Group)
                                            .aria_label(origin.clone())
                                            .child(origin.clone())
                                            .tooltip(move |w, cx| {
                                                Tooltip::new(origin.clone()).build(w, cx)
                                            })
                                    }),
                            ),
                    ),
            );
        let mut body = div()
            .id("git-operations-scroll")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .when(!recovering, |body| body.max_w(px(1040.)).mx_auto())
            .flex()
            .flex_col()
            .gap_3()
            .px_5()
            .py_3();
        let refresh = Button::new("git-reload")
            .small()
            .ghost()
            .label(message("refresh"))
            .disabled(self.running() || self.loading.is_some())
            .on_click(cx.listener(|view, _, w, cx| view.reload(w, cx)));
        if let Some(state) = &self.state {
            body = if let Some(session) = &state.bisect {
                if recovering {
                    body.child(self.recovery(state, compact, refresh, cx))
                        .child(self.bisect_session_panel(session, None, cx))
                } else {
                    body.child(self.bisect_session_panel(session, Some(refresh), cx))
                }
            } else if recovering {
                body.child(self.recovery(state, compact, refresh, cx))
            } else {
                body.child(self.start_form(compact, refresh, cx))
            };
        } else {
            body = body.child(div().flex().child(refresh));
        }
        let mut notice = self.command_notice();
        for error in [
            self.load_error.as_ref().map(diagnostic),
            self.preview_error.as_ref().map(write_error),
        ]
        .into_iter()
        .flatten()
        {
            let text = match notice {
                Some((_, previous)) if previous != error => format!("{error}\n{previous}"),
                _ => error,
            };
            notice = Some((Role::Alert, text));
        }
        let notice = notice.map(|(role, text)| (role, text.into()));
        page.child(body.overflow_y_scrollbar()).child(
            div()
                .w_full()
                .when(!recovering, |footer| footer.max_w(px(1040.)).mx_auto())
                .child(panel_feedback(self.progress_label(), notice).px_5()),
        )
    }
}

impl OperationsView {
    fn conflict_menu_target(
        &mut self,
        target: &Conflict,
        stage: Option<ConflictStage>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.running() || self.loading.is_some() || self.load_error.is_some() {
            return false;
        }
        let Some(file) =
            self.state
                .as_ref()
                .and_then(|state| {
                    state.conflicts.iter().find(|file| {
                        file.path() == target.path() && file.stages() == target.stages()
                    })
                })
                .cloned()
        else {
            return false;
        };
        if stage.is_some_and(|stage| file.stages().get(stage).is_none()) {
            return false;
        }
        self.read_file_with_choice(file, stage.map(Choice::Take), w, cx);
        true
    }

    fn progress_label(&self) -> Option<SharedString> {
        let Some((action, progress)) = self.running else {
            if let Some(read) = &self.reading
                && self.selected.as_deref() != Some(read.path.as_path())
            {
                return Some(
                    format!("{} · {}", message("git_loading"), read.path.display()).into(),
                );
            }
            return (self.loading.is_some() || self.reading.is_some())
                .then(|| message("git_loading"));
        };
        let mut text = t!("repo_running", action = message(action)).into_owned();
        if let Some(progress) = progress {
            let stage = match progress.stage {
                "Rebasing" => "git_rebase_progress",
                "Updating files" => "repo_updating_files",
                "Checking out files" => "repo_checkout",
                "Filtering content" => "repo_filtering",
                _ => "repo_updating_refs",
            };
            text.push(' ');
            text.push_str(&message(stage));
            if let Some(percent) = progress.percent {
                text.push_str(&format!(" {percent}%"));
            }
        }
        Some(text.into())
    }

    fn command_notice(&self) -> Option<(Role, String)> {
        Some(match self.notice.as_ref()? {
            Notice::Invalid(key) => (Role::Alert, message(key).to_string()),
            Notice::Failed(error) => (Role::Alert, write_error(error)),
            Notice::Done(action) => (
                Role::Status,
                t!("repo_complete", action = message(action)).into_owned(),
            ),
            Notice::Paused(_)
                if self
                    .state
                    .as_ref()
                    .is_some_and(|state| state.operation.is_some()) =>
            {
                return None;
            }
            Notice::Paused(action) => (
                Role::Status,
                t!("git_paused", action = message(action)).into_owned(),
            ),
        })
    }

    fn start_form(&self, compact: bool, refresh: Button, cx: &Context<Self>) -> impl IntoElement {
        let busy = self.running();
        let unavailable = busy || self.loading.is_some() || self.load_error.is_some();
        let editing_plan = self.plan.as_ref().is_some_and(|plan| plan.steps.is_some());
        let mut choices = Toolbar::new("git-operation-choices")
            .aria_label(message("git_operations"))
            .flex()
            .flex_wrap()
            .gap_2();
        for action in HistoryAction::ACTIONS {
            let selected = !self.show_bisect && self.action.key() == action.key();
            choices = choices.child(
                Button::new(action.key())
                    .small()
                    .selected(selected)
                    .toggled(selected)
                    .label(message(action.key()))
                    .disabled(busy || editing_plan)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.show_bisect || view.action.key() != action.key() {
                            view.action = action;
                            view.show_bisect = false;
                            view.plan = None;
                            view.notice = None;
                            cx.notify();
                        }
                    })),
            );
        }
        choices = choices.child(
            Button::new("git-bisect-choice")
                .small()
                .selected(self.show_bisect)
                .toggled(self.show_bisect)
                .label(message("git_bisect"))
                .disabled(busy || editing_plan)
                .on_click(cx.listener(|view, _, _, cx| {
                    view.show_bisect = true;
                    view.notice = None;
                    cx.notify();
                })),
        );
        if self.show_bisect {
            return div()
                .flex_none()
                .flex()
                .flex_col()
                .gap_3()
                .child(choices)
                .child(
                    div()
                        .flex()
                        .gap_3()
                        .when(compact, |row| row.flex_col())
                        .child(
                            div()
                                .min_w_0()
                                .when(!compact, |column| column.flex_1())
                                .child(field("git_bisect_good_input", &self.bisect_good, busy)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .when(!compact, |column| column.flex_1())
                                .child(field("git_bisect_bad_input", &self.bisect_bad, busy)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("git-bisect-start")
                                .primary()
                                .label(message("git_bisect_start"))
                                .disabled(unavailable)
                                .on_click(
                                    cx.listener(|view, _, w, cx| view.plan_bisect(None, w, cx)),
                                ),
                        )
                        .child(refresh),
                );
        }
        let target = if matches!(
            self.action,
            HistoryAction::CherryPick | HistoryAction::Revert | HistoryAction::Reset(_)
        ) {
            "git_target_commit"
        } else {
            "git_target_ref"
        };
        let mut form = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .child(choices)
            .child(field(target, &self.target, busy || editing_plan));
        if matches!(
            self.action,
            HistoryAction::CherryPick | HistoryAction::Revert
        ) {
            form = form.child(field("git_mainline", &self.mainline, busy || editing_plan));
        }
        if let HistoryAction::Reset(mode) = self.action {
            let mut buttons = Toolbar::new("git-reset-modes")
                .aria_label(message("git_reset"))
                .flex()
                .flex_wrap()
                .gap_2();
            for (choice, key) in [
                (ResetMode::Soft, "git_reset_soft"),
                (ResetMode::Mixed, "git_reset_mixed"),
                (ResetMode::Hard, "git_reset_hard"),
            ] {
                buttons = buttons.child(
                    Button::new(key)
                        .small()
                        .label(message(key))
                        .disabled(busy)
                        .selected(mode == choice)
                        .toggled(mode == choice)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.action = HistoryAction::Reset(choice);
                            view.plan = None;
                            view.notice = None;
                            cx.notify();
                        })),
                );
            }
            form = form.child(buttons).child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(message(reset_risk(mode))),
            );
        }
        if let Some(steps) = self.plan.as_ref().and_then(|plan| plan.steps.as_ref()) {
            form = form.child(self.rebase_editor(steps, unavailable, cx));
        } else {
            form = form.child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("git-prepare-operation")
                            .primary()
                            .label(message("git_review_operation"))
                            .disabled(unavailable)
                            .on_click(cx.listener(|view, _, w, cx| view.plan_start(w, cx))),
                    )
                    .child(refresh),
            );
        }
        form
    }

    fn bisect_session_panel(
        &self,
        session: &BisectSession,
        refresh: Option<Button>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let unavailable = self.running() || self.loading.is_some() || self.load_error.is_some();
        let blocked = refresh.is_none();
        let action_disabled = unavailable || blocked;
        let can_mark = matches!(session.phase, BisectPhase::Testing(_));
        let origin = match &session.origin {
            BisectOrigin::Branch(branch) => branch.to_string_lossy().into_owned(),
            BisectOrigin::Detached(id) => origin_label(None, Some(id)),
        };
        let (label, candidates): (String, &[String]) = match &session.phase {
            BisectPhase::Waiting => (message("git_bisect_waiting").to_string(), &[]),
            BisectPhase::Testing(id) => (t!("git_bisect_current", id = id).into_owned(), &[]),
            BisectPhase::FirstBad(id) => (t!("git_bisect_first_bad", id = id).into_owned(), &[]),
            BisectPhase::Ambiguous(ids) => (message("git_bisect_ambiguous").to_string(), ids),
            BisectPhase::Interrupted => (message("git_bisect_interrupted").to_string(), &[]),
        };
        let mut summary = div()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .bg(cx.theme().muted)
            .px_3()
            .py_2()
            .child(
                div()
                    .text_size(px(16.))
                    .line_height(px(24.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(status("git-bisect-state", label, false)),
            )
            .child(
                Label::new(t!("git_bisect_origin", origin = origin).into_owned())
                    .text_color(cx.theme().muted_foreground),
            );
        if !can_mark {
            summary = summary.child(Label::new(
                t!("git_bisect_session_head", id = session.current).into_owned(),
            ));
        }
        let mut panel = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("git-bisect-heading", "git_bisect"))
            .child(summary);
        let mut actions = Toolbar::new("git-bisect-actions")
            .aria_label(message("git_bisect"))
            .flex()
            .flex_wrap()
            .gap_2();
        if session.writable() {
            for action in [
                BisectAction::Good,
                BisectAction::Bad,
                BisectAction::Skip,
                BisectAction::Reset,
            ] {
                let key = bisect_action_key(session, action);
                if action != BisectAction::Reset && !can_mark {
                    continue;
                }
                actions =
                    actions.child(
                        Button::new(key)
                            .label(message(key))
                            .when(!can_mark && action == BisectAction::Reset, |button| {
                                button.primary()
                            })
                            .disabled(action_disabled)
                            .on_click(cx.listener(move |view, _, w, cx| {
                                view.plan_bisect(Some(action), w, cx)
                            })),
                    );
            }
        } else {
            let text = if session.no_checkout {
                message("git_bisect_no_checkout").to_string()
            } else {
                t!(
                    "git_bisect_custom_terms",
                    good = session.terms.0,
                    bad = session.terms.1
                )
                .into_owned()
            };
            panel = panel.child(status("git-bisect-read-only", text, false));
        }
        if blocked {
            panel = panel.child(status(
                "git-bisect-other-operation",
                message("git_resolve_before_start").to_string(),
                false,
            ));
        }
        panel = panel.child(actions.when_some(refresh, |actions, refresh| actions.child(refresh)));
        let mut boundaries = div()
            .flex()
            .flex_col()
            .gap_1()
            .text_color(cx.theme().muted_foreground);
        for (index, id) in candidates.iter().enumerate() {
            boundaries = boundaries.child(
                div()
                    .id(("git-bisect-possible-first-bad", index))
                    .role(Role::Group)
                    .aria_label(id.clone())
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(id.clone()),
            );
        }
        if let Some(bad) = &session.bad {
            boundaries = boundaries.child(Label::new(
                t!("git_bisect_boundary_bad", id = bad).into_owned(),
            ));
        }
        for good in &session.good {
            boundaries = boundaries.child(
                Label::new(t!("git_bisect_boundary_good", id = good).into_owned())
                    .id(format!("git-bisect-good-{good}")),
            );
        }
        for skipped in &session.skipped {
            boundaries = boundaries.child(
                Label::new(t!("git_bisect_skipped", id = skipped).into_owned())
                    .id(format!("git-bisect-skipped-{skipped}")),
            );
        }
        panel.child(boundaries)
    }

    fn rebase_editor(
        &self,
        steps: &[RebaseStep],
        unavailable: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let mut table = div().flex().flex_col().gap_2().child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(message("git_rebase_plan")),
        );
        if steps.is_empty() {
            table = table.child(message("git_rebase_empty"));
        } else {
            table = table.child(
                uniform_list(
                    "git-rebase-steps",
                    steps.len(),
                    cx.processor(|view, range, _, cx| view.rebase_rows(range, cx)),
                )
                .h(px(38. * steps.len().min(10) as f32))
                .border_1()
                .border_color(cx.theme().border),
            );
        }
        table.child(
            div()
                .flex()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new("git-start-rebase")
                        .primary()
                        .label(message("git_rebase_review"))
                        .disabled(unavailable)
                        .on_click(cx.listener(|view, _, w, cx| view.confirm_plan(w, cx))),
                )
                .child(
                    Button::new("git-cancel-plan")
                        .label(message("diff_cancel"))
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.plan = None;
                            view.notice = None;
                            cx.notify();
                        })),
                ),
        )
    }

    fn rebase_rows(&self, range: Range<usize>, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(steps) = self.plan.as_ref().and_then(|plan| plan.steps.as_ref()) else {
            return Vec::new();
        };
        range
            .filter_map(|i| steps.get(i).map(|step| (i, step)))
            .map(|(i, step)| {
                let oid = &step.commit[..8];
                let id: SharedString = step.commit.clone().into();
                let mut row = div()
                    .id((ElementId::from("rebase-row"), id.clone()))
                    .role(Role::Group)
                    .aria_label(format!("{oid} {}", step.subject))
                    .h(px(38.))
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap_2()
                    .px_2()
                    .border_b_1()
                    .border_color(cx.theme().border);
                row = row
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(oid.to_owned()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(step.subject.clone()),
                    );
                let view = cx.entity().downgrade();
                let action = step.action;
                row = row.child(
                    Button::new((ElementId::from("rebase-action"), id.clone()))
                        .small()
                        .label(message(rebase_action_key(action)))
                        .accessibility_label(
                            t!(
                                "git_rebase_step_action",
                                commit = oid,
                                action = message(rebase_action_key(action))
                            )
                            .into_owned(),
                        )
                        .on_click(|_, _, _| {})
                        .dropdown_menu(move |mut menu, _, _| {
                            for choice in [
                                RebaseAction::Pick,
                                RebaseAction::Edit,
                                RebaseAction::Squash,
                                RebaseAction::Fixup,
                                RebaseAction::Drop,
                            ] {
                                let view = view.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(message(rebase_action_key(choice)))
                                        .checked(action == choice)
                                        .on_click(move |_, _, cx| {
                                            let _ = view.update(cx, |view, cx| {
                                                if let Some(step) = view
                                                    .plan
                                                    .as_mut()
                                                    .and_then(|plan| plan.steps.as_mut())
                                                    .and_then(|steps| steps.get_mut(i))
                                                {
                                                    step.action = choice;
                                                    view.notice = None;
                                                    cx.notify();
                                                }
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                );
                for (key, arrow, other) in [
                    ("git_move_up", "↑", i.checked_sub(1)),
                    ("git_move_down", "↓", (i + 1 < steps.len()).then_some(i + 1)),
                ] {
                    row = row.child(
                        Button::new((ElementId::from(key), id.clone()))
                            .small()
                            .ghost()
                            .label(arrow)
                            .tooltip(message(key))
                            .accessibility_label(format!("{} {oid}", message(key)))
                            .disabled(other.is_none())
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(index) = other
                                    && let Some(steps) =
                                        view.plan.as_mut().and_then(|plan| plan.steps.as_mut())
                                {
                                    steps.swap(i, index);
                                    view.notice = None;
                                    cx.notify();
                                }
                            })),
                    );
                }
                row.into_any_element()
            })
            .collect()
    }

    fn recovery(
        &self,
        state: &State,
        compact: bool,
        refresh: Button,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let operation = state.operation;
        let kind = operation.map_or(OperationKind::Unknown, |operation| operation.kind);
        let count = operation.map_or(state.conflicts.len(), |operation| {
            operation.conflicts.max(state.conflicts.len())
        });
        let label = t!(
            "git_recovery_status",
            operation = message(kind_key(kind)),
            count = count
        )
        .into_owned();
        let busy = self.running() || self.loading.is_some() || self.load_error.is_some();
        let can_continue =
            operation.is_some_and(Operation::can_continue) && state.conflicts.is_empty();
        let can_abort = operation.is_some_and(Operation::can_abort);
        let mut panel = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .child(status("git-recovery-status", label, false))
            .when_some(
                operation.and_then(|operation| operation.progress),
                |panel, progress| {
                    panel.child(status(
                        "git-rebase-steps-progress",
                        t!(
                            "git_step_progress",
                            current = progress.current,
                            total = progress.total
                        )
                        .into_owned(),
                        false,
                    ))
                },
            )
            .child(attach(
                Toolbar::new("git-recovery-actions")
                    .aria_label(message("git_operations"))
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("git-continue")
                            .primary()
                            .label(message("git_continue"))
                            .disabled(busy || !can_continue)
                            .on_click(cx.listener(|view, _, w, cx| view.continue_operation(w, cx))),
                    )
                    .child(
                        Button::new("git-abort")
                            .label(message("git_abort"))
                            .disabled(busy || !can_abort)
                            .on_click(cx.listener(|view, _, w, cx| view.plan_abort(w, cx))),
                    )
                    .child(refresh),
                {
                    let view = cx.entity().downgrade();
                    let origin = state.worktree.clone();
                    move |mut menu, _, _| {
                        for (key, enabled, abort) in [
                            ("git_continue", can_continue, false),
                            ("git_abort", can_abort, true),
                        ] {
                            let origin = origin.clone();
                            menu = menu.item(target_item(
                                message(key),
                                enabled && !busy,
                                view.clone(),
                                move |this, w, cx| {
                                    if this.running()
                                        || this.loading.is_some()
                                        || this.load_error.is_some()
                                        || this.state.as_ref().is_none_or(|state| {
                                            state.worktree != origin
                                                || state.operation != operation
                                                || !abort && !state.conflicts.is_empty()
                                        })
                                    {
                                        return false;
                                    }
                                    if abort {
                                        this.plan_abort(w, cx);
                                    } else {
                                        this.continue_operation(w, cx);
                                    }
                                    true
                                },
                            ));
                        }
                        menu
                    }
                },
            ));
        if !can_abort || !can_continue {
            panel = panel.child(status(
                "git-recovery-availability",
                message(if !can_abort {
                    "git_no_recovery"
                } else {
                    "git_resolve_before_continue"
                })
                .to_string(),
                false,
            ));
        }
        if !state.conflicts.is_empty() {
            let mut list = div()
                .id("git-conflict-files")
                .role(Role::ListBox)
                .aria_label(message("git_conflict_files"))
                .flex()
                .flex_col()
                .max_h(px(if compact { 138. } else { 470. }))
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(cx.theme().sidebar)
                .when(!compact, |list| list.w(px(212.)).flex_shrink_0());
            for (index, file) in state.conflicts.iter().enumerate() {
                let path = file.path().display().to_string();
                let selected = self.selected.as_deref() == Some(file.path());
                let target = file.clone();
                let click = target.clone();
                let button = Button::new(("git-conflict-file", index))
                    .small()
                    .ghost()
                    .label(path.clone())
                    .tooltip(path.clone())
                    .accessibility_label(t!("git_unresolved_file", file = path).into_owned())
                    .selected(selected)
                    .toggled(selected)
                    .disabled(self.running())
                    .on_click(
                        cx.listener(move |view, _, w, cx| view.read_file(click.clone(), w, cx)),
                    );
                let worktree_path = self.tree.root_path.join(target.path());
                let view = cx.entity().downgrade();
                list = list.child(attach(button, move |mut menu, _, _| {
                    let file = target.clone();
                    menu = menu.item(target_item(
                        message("changes_review"),
                        !busy,
                        view.clone(),
                        move |this, w, cx| this.conflict_menu_target(&file, None, w, cx),
                    ));
                    for stage in STAGES {
                        let file = target.clone();
                        let label = t!(
                            "git_take_side_named",
                            side = message(stage_key(stage, kind))
                        )
                        .into_owned();
                        let enabled = !busy && target.stages().get(stage).is_some();
                        menu = menu.item(target_item(
                            label.into(),
                            enabled,
                            view.clone(),
                            move |this, w, cx| this.conflict_menu_target(&file, Some(stage), w, cx),
                        ));
                    }
                    menu.item(copy_item(
                        message("menu_copy_path"),
                        worktree_path.display().to_string(),
                    ))
                }));
            }
            for path in &self.resolved {
                list = list.child(
                    div()
                        .px_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("git_resolved_file", file = path.display()).into_owned()),
                );
            }
            let detail = self.conflict_detail(state, compact, cx);
            panel = panel.child(
                div()
                    .flex()
                    .gap_3()
                    .when(compact, |d| d.flex_col())
                    .items_start()
                    .child(list.overflow_y_scrollbar())
                    .child(detail),
            );
        } else if !self.resolved.is_empty() {
            for path in &self.resolved {
                panel = panel.child(
                    div()
                        .text_xs()
                        .child(t!("git_resolved_file", file = path.display()).into_owned()),
                );
            }
        }
        panel
    }

    fn conflict_detail(
        &self,
        state: &State,
        compact: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let mut detail = div().flex_1().w_full().min_w_0().flex().flex_col().gap_2();
        let selected = self
            .selected
            .as_ref()
            .and_then(|path| state.conflicts.iter().find(|file| file.path() == path));
        if let Some(file) = selected {
            let previous = state
                .conflicts
                .iter()
                .take_while(|other| other.path() != file.path())
                .last()
                .cloned();
            let next = state
                .conflicts
                .iter()
                .skip_while(|other| other.path() != file.path())
                .nth(1)
                .cloned();
            let mut bar = Toolbar::new("git-conflict-navigation")
                .aria_label(message("git_conflict_files"))
                .flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(FontWeight::MEDIUM)
                        .child(file.path().display().to_string()),
                );
            for (key, target) in [
                ("git_previous_conflict", previous),
                ("git_next_conflict", next),
                ("git_reload_file", Some(file.clone())),
            ] {
                bar = bar.child(
                    Button::new(key)
                        .small()
                        .ghost()
                        .label(message(key))
                        .disabled(self.running() || target.is_none())
                        .on_click(cx.listener(move |view, _, w, cx| {
                            if let Some(file) = &target {
                                view.read_file(file.clone(), w, cx);
                            }
                        })),
                );
            }
            detail = detail.child(bar);
        }
        let Some(preview) = &self.preview else {
            return detail;
        };
        if compact {
            let sources = STAGES
                .into_iter()
                .map(Source::Stage)
                .chain([Source::Result]);
            let selected = sources
                .clone()
                .position(|source| source == self.source)
                .unwrap_or(STAGES.len());
            let tabs = TabBar::new("git-conflict-sources")
                .outline()
                .small()
                .menu(true)
                .selected_index(selected)
                .children(sources.map(|source| {
                    let key = match source {
                        Source::Stage(stage) => stage_key(stage, preview.review.operation()),
                        Source::Result => "git_result",
                    };
                    Tab::new().label(message(key))
                }))
                .on_click(cx.listener(|view, index: &usize, _, cx| {
                    view.source = STAGES
                        .get(*index)
                        .copied()
                        .map_or(Source::Result, Source::Stage);
                    cx.notify();
                }));
            detail = detail.child(tabs).child(match self.source {
                Source::Stage(stage) => {
                    self.stage_pane(preview, stage, 240., cx).into_any_element()
                }
                Source::Result => self.result_pane(preview, cx).into_any_element(),
            });
        } else {
            detail = detail
                .child(
                    div().flex().gap_2().children(
                        STAGES
                            .into_iter()
                            .map(|stage| self.stage_pane(preview, stage, 132., cx)),
                    ),
                )
                .child(self.result_pane(preview, cx));
        }
        detail
    }

    fn stage_pane(
        &self,
        preview: &Preview,
        stage: ConflictStage,
        height: f32,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let title = message(stage_key(stage, preview.review.operation()));
        let entry = preview.review.conflict().stages().get(stage);
        let choice = Choice::Take(stage);
        let mut pane = review_group(px(4.), cx)
            .child(div().font_weight(FontWeight::MEDIUM).child(title.clone()));
        if let Some(entry) = entry {
            let mut identifiers = div().flex().h(px(20.)).min_w_0().items_center().gap_2();
            if let Some(commit) = preview.review.context_commit(stage) {
                identifiers = identifiers.child(
                    div()
                        .id("git-version-context")
                        .role(Role::Group)
                        .aria_label(t!("git_context_commit", commit = commit).into_owned())
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .truncate()
                        .child(t!("git_context_commit", commit = &commit[..12]).into_owned()),
                );
            }
            identifiers = identifiers.child(
                div()
                    .id("git-version-blob")
                    .role(Role::Group)
                    .aria_label(
                        t!("git_context_object", object = entry.object_id.as_str()).into_owned(),
                    )
                    .text_xs()
                    .flex_shrink_0()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().muted_foreground)
                    .child(entry.object_id[..12].to_owned()),
            );
            pane = pane.child(identifiers);
            if preview.text_sides[stage as usize] {
                pane = pane.child(
                    Editor::new(&self.versions[stage as usize])
                        .h(px(height))
                        .readonly(true)
                        .aria_label(title.clone()),
                );
            } else {
                pane = pane.child(status(
                    "git-version-unavailable",
                    message(if entry.mode == ConflictMode::Gitlink {
                        "git_gitlink"
                    } else {
                        "git_binary"
                    })
                    .to_string(),
                    false,
                ));
            }
        } else {
            pane = pane.child(status(
                "git-version-unavailable",
                message(if stage == ConflictStage::Base {
                    "git_missing_base"
                } else {
                    "git_missing_side"
                })
                .to_string(),
                false,
            ));
        }
        let pane = pane.child(
            div().flex().child(
                Button::new(("git-take-side", stage as usize))
                    .small()
                    .label(message(if entry.is_none() {
                        "git_choose_deletion"
                    } else {
                        "git_take_version"
                    }))
                    .accessibility_label(t!("git_take_side_named", side = &title).into_owned())
                    .disabled(self.review_unavailable())
                    .selected(self.choice == choice)
                    .toggled(self.choice == choice)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.choice = choice;
                        view.source = Source::Result;
                        view.notice = None;
                        cx.notify();
                    })),
            ),
        );
        div()
            .id(("git-conflict-version", stage as usize))
            .role(Role::Group)
            .aria_label(title)
            .flex_1()
            .min_w_0()
            .child(pane)
    }

    fn result_pane(&self, preview: &Preview, cx: &Context<Self>) -> GroupBox {
        let mut panel = review_group(px(8.), cx).child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(message("git_result")),
        );
        let deleting = match self.choice {
            Choice::Delete => true,
            Choice::Take(stage) => preview.review.conflict().stages().get(stage).is_none(),
            Choice::Edit => false,
        };
        panel = panel.child(
            Toolbar::new("git-result-actions")
                .aria_label(message("git_result"))
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("git-edit-result")
                        .small()
                        .label(message("git_edit_result"))
                        .disabled(!preview.editable || self.review_unavailable())
                        .selected(self.choice == Choice::Edit)
                        .toggled(self.choice == Choice::Edit)
                        .on_click(cx.listener(|view, _, w, cx| {
                            view.choice = Choice::Edit;
                            view.notice = None;
                            w.focus(&view.editor.read(cx).focus_handle(cx), cx);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("git-delete-result")
                        .small()
                        .label(message("git_choose_deletion"))
                        .disabled(self.review_unavailable())
                        .selected(self.choice == Choice::Delete)
                        .toggled(self.choice == Choice::Delete)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.choice = Choice::Delete;
                            view.notice = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("git-apply-result")
                        .small()
                        .with_variant(if deleting {
                            ButtonVariant::Danger
                        } else {
                            ButtonVariant::Primary
                        })
                        .label(message(if deleting {
                            "git_apply_deletion"
                        } else {
                            "git_apply_result"
                        }))
                        .disabled(
                            self.review_unavailable()
                                || (!preview.editable && self.choice == Choice::Edit),
                        )
                        .on_click(cx.listener(|view, _, w, cx| view.apply_file(w, cx))),
                ),
        );
        match self.choice {
            Choice::Edit if preview.editable => {
                if has_conflict_markers(&preview.initial) {
                    panel = panel.child(
                        div()
                            .id("git-result-conflict-markers")
                            .role(Role::Status)
                            .aria_label(message("git_edit_conflict_markers"))
                            .child(Alert::warning(
                                "git-markers-warning",
                                message("git_edit_conflict_markers"),
                            )),
                    );
                }
                panel = panel.child(
                    Editor::new(&self.editor)
                        .h(px(170.))
                        .disabled(self.running())
                        .readonly(self.reading.is_some())
                        .aria_label(message("git_result")),
                );
            }
            Choice::Edit => panel = panel.child(message("git_choose_for_binary")),
            _ if deleting => panel = panel.child(message("git_result_deletion")),
            Choice::Take(stage) => {
                let label = message(stage_key(stage, preview.review.operation()));
                panel = panel.child(t!("git_result_version", side = label).into_owned());
            }
            Choice::Delete => unreachable!("deletion handled above"),
        }
        panel
    }
}

fn review_group(gap: Pixels, cx: &App) -> GroupBox {
    let mut content = StyleRefinement::default();
    content.gap.height = Some(gap.into());
    content.text.color = Some(cx.theme().foreground);
    GroupBox::new()
        .p_2()
        .border_1()
        .border_color(cx.theme().border)
        .rounded_md()
        .content_style(content)
}

fn field(key: &'static str, input: &Entity<InputState>, disabled: bool) -> impl IntoElement {
    div().id(key).max_w(px(620.)).child(
        Field::new()
            .label_fn(move |_, _| {
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::NORMAL)
                    .child(message(key))
            })
            .child(
                Input::new(input)
                    .disabled(disabled)
                    .aria_label(message(key)),
            ),
    )
}

fn status(id: &'static str, text: String, error: bool) -> impl IntoElement {
    div()
        .id(id)
        .role(if error { Role::Alert } else { Role::Status })
        .aria_label(text.clone())
        .child(if error {
            Alert::error(id, text).into_any_element()
        } else {
            text.into_any_element()
        })
}

fn write_error(error: &WriteError) -> String {
    match error {
        WriteError::Stale => message("git_state_changed").to_string(),
        WriteError::Git(GitError::Io(error)) => match error.to_string().as_str() {
            "finish or abort the current Git operation first" => {
                message("git_resolve_before_start").to_string()
            }
            "resolve and stage each conflict before continuing" => {
                message("git_resolve_before_continue").to_string()
            }
            "the operation would overwrite an untracked or ignored path" => {
                message("git_untracked_risk").to_string()
            }
            "bisect requires an existing HEAD commit" => {
                message("git_bisect_needs_head").to_string()
            }
            "the bisect boundaries are reversed or identical" => {
                message("git_bisect_bad_boundaries").to_string()
            }
            "the bisect starting branch is unavailable" => {
                message("git_bisect_origin_unavailable").to_string()
            }
            "the bisect starting branch is in use by another worktree" => {
                message("git_bisect_origin_in_use").to_string()
            }
            "a branch name can shadow a bisect commit ID" => {
                message("git_bisect_shadowed_commit").to_string()
            }
            "preserve your tracked or staged edits before changing the bisect checkout" => {
                message("git_bisect_keep_edits").to_string()
            }
            "this bisect session is read-only" => message("git_bisect_read_only").to_string(),
            "there is no active bisect candidate to mark" => {
                message("git_bisect_interrupted").to_string()
            }
            _ => format!("{}\n{error}", message("repo_git_failed")),
        },
        WriteError::Git(error) => diagnostic(error),
    }
}

fn stage_key(stage: ConflictStage, kind: OperationKind) -> &'static str {
    match (stage, kind) {
        (ConflictStage::Base, _) => "git_stage_base",
        (ConflictStage::Current, OperationKind::Rebase) => "git_stage_onto",
        (ConflictStage::Incoming, OperationKind::Rebase) => "git_stage_replaying",
        (ConflictStage::Current, _) => "git_stage_current",
        (ConflictStage::Incoming, _) => "git_stage_incoming",
    }
}

fn rebase_action_key(action: RebaseAction) -> &'static str {
    match action {
        RebaseAction::Pick => "git_action_pick",
        RebaseAction::Edit => "git_action_edit",
        RebaseAction::Squash => "git_action_squash",
        RebaseAction::Fixup => "git_action_fixup",
        RebaseAction::Drop => "git_action_drop",
    }
}
