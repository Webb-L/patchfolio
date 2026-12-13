use super::batch::{BatchEvent, batch_message};
use super::*;
use crate::git::{
    GitError,
    dashboard::{SyncStatus, WorktreeActivity, recent_commits},
    history::{ACTIVITY_LIMIT, Commit, HeadOperation},
    refs::BatchAction,
};
use crate::ui::context_menu::{attach, copy_item, target_item};
use gpui_kit::base::{ToggleGroup, Toolbar};
use gpui_kit::component::{
    Disableable, Selectable,
    checkbox::Checkbox,
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
    scroll::ScrollableElement,
    tag::Tag,
    tooltip::Tooltip,
};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Attention,
    Changes,
    Sync,
}

impl Filter {
    const OPTIONS: [(Self, &'static str); 4] = [
        (Self::All, "dashboard_all_worktrees"),
        (Self::Attention, "dashboard_attention"),
        (Self::Changes, "dashboard_changed"),
        (Self::Sync, "dashboard_sync_pending"),
    ];

    fn matches(self, row: &Row<'_>) -> bool {
        match self {
            Self::All => true,
            Self::Attention => row.priority() <= 3,
            Self::Changes => row.member.outline.file_count() > 0,
            Self::Sync => matches!(
                row.sync(),
                Some(Ok(SyncStatus::Compared { ahead, behind, .. })) if *ahead > 0 || *behind > 0
            ),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ActivityFilter {
    #[default]
    All,
    Commit,
    Operation,
    Batch(BatchAction),
}

#[derive(Default)]
struct RepoOverview {
    request: Option<Arc<AtomicBool>>,
    data: Option<RepoActivity>,
}

struct RepoActivity {
    worktrees: BTreeMap<usize, WorktreeActivity>,
    commits: Result<(usize, Vec<Commit>), GitError>,
}

impl RepoActivity {
    fn read(trees: Vec<(usize, Worktree)>, flag: &AtomicBool) -> Self {
        let worktrees: BTreeMap<_, _> = trees
            .iter()
            .map(|(i, tree)| (*i, WorktreeActivity::read(tree, flag)))
            .collect();
        let detached: Vec<_> = worktrees
            .values()
            .filter_map(|data| data.detached.clone())
            .collect();
        let mut commits = Err(GitError::Cancelled);
        for (i, tree) in trees {
            commits = recent_commits(&tree, &detached, flag).map(|rows| (i, rows));
            if commits.is_ok() || flag.load(Ordering::Acquire) {
                break;
            }
        }
        Self { worktrees, commits }
    }
}

pub(super) struct Dashboard {
    search: Entity<InputState>,
    filter: Filter,
    activity_filter: ActivityFilter,
    pub(super) selected: BTreeSet<usize>,
    repos: HashMap<PathBuf, RepoOverview>,
    page_scroll: ScrollHandle,
    list_scroll: ScrollHandle,
    activity_scroll: ScrollHandle,
    activity_focus: FocusHandle,
}

impl Dashboard {
    pub(super) fn new(w: &mut Window, cx: &mut Context<FolderView>) -> Self {
        let search = cx.new(|cx| InputState::new(w, cx).placeholder(message("dashboard_search")));
        cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.overview.rewind_list();
                cx.notify();
            }
        })
        .detach();
        Self {
            search,
            filter: Filter::All,
            activity_filter: ActivityFilter::All,
            selected: BTreeSet::new(),
            repos: HashMap::new(),
            page_scroll: ScrollHandle::new(),
            list_scroll: ScrollHandle::new(),
            activity_scroll: ScrollHandle::new(),
            activity_focus: cx.focus_handle(),
        }
    }

    fn rewind_list(&self) {
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.page_scroll.set_offset(point(px(0.), px(0.)));
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        for request in self.repos.values().filter_map(|repo| repo.request.as_ref()) {
            request.store(true, Ordering::Release);
        }
    }
}

struct Row<'a> {
    index: usize,
    member: &'a Member,
    detail: Option<&'a WorktreeActivity>,
}

impl Row<'_> {
    fn sync(&self) -> Option<&Result<SyncStatus, GitError>> {
        self.detail.map(|detail| &detail.sync)
    }

    fn priority(&self) -> u8 {
        let m = self.member;
        let counts = m.counts.as_ref();
        if counts.is_some_and(|count| count.conflicts > 0) {
            0
        } else if counts.is_some_and(|count| matches!(count.operation, Ok(true))) {
            1
        } else if m.error.is_some()
            || m.monitor_error.is_some()
            || counts.is_some_and(|count| count.operation.is_err())
            || matches!(self.sync(), Some(Err(_)))
        {
            2
        } else if matches!(self.sync(), Some(Ok(SyncStatus::Missing(_)))) {
            3
        } else if m.outline.file_count() > 0 {
            4
        } else if Filter::Sync.matches(self) {
            5
        } else {
            6
        }
    }

    fn matches_search(&self, text: &str) -> bool {
        text.is_empty()
            || self.member.name.to_lowercase().contains(text)
            || dunce::simplified(&self.member.tree.root_path)
                .to_string_lossy()
                .to_lowercase()
                .contains(text)
            || self.member.changes.as_ref().is_some_and(|list| {
                list.branch()
                    .to_string_lossy()
                    .to_lowercase()
                    .contains(text)
            })
    }
}

enum Activity<'a> {
    Commit(usize, &'a Commit),
    Operation(usize, &'a HeadOperation),
    Batch(&'a BatchEvent),
}

impl Activity<'_> {
    fn time(&self) -> (i64, i32) {
        match self {
            Self::Commit(_, c) => (c.timestamp, 0),
            Self::Operation(_, op) => (op.timestamp, 0),
            Self::Batch(event) => (event.time.as_second(), event.time.subsec_nanosecond()),
        }
    }

    fn kind(&self) -> ActivityFilter {
        match self {
            Self::Commit(..) => ActivityFilter::Commit,
            Self::Operation(..) => ActivityFilter::Operation,
            Self::Batch(event) => ActivityFilter::Batch(event.action),
        }
    }
}

impl FolderView {
    pub(in crate::ui) fn update_dashboard_language(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overview.search.update(cx, |input, cx| {
            input.set_placeholder(message("dashboard_search"), w, cx);
        });
        self.batch.update_language(w, cx);
    }

    pub(in crate::ui) fn show_dashboard(&mut self, cx: &mut Context<Self>) {
        self.dashboard = true;
        self.files.stop_expansion();
        self.files.clear_inline_blame(cx);
        self.stop_history_paging(None);
        let repos: BTreeSet<_> = self
            .members
            .iter()
            .filter(|m| m.present && !m.waiting_for_watch)
            .filter(|m| {
                !self.overview.repos.contains_key(&m.tree.common_git_dir)
                    || self.membership.is_none()
                    || m.monitor_error.is_some()
            })
            .map(|m| m.tree.common_git_dir.clone())
            .collect();
        for repo in repos {
            self.refresh_dashboard_repo(repo, cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_dashboard_repo(&mut self, key: PathBuf, cx: &mut Context<Self>) {
        let mut trees: Vec<_> = self
            .members
            .iter()
            .enumerate()
            .filter(|(_, m)| m.present && m.tree.common_git_dir == key)
            .map(|(i, m)| (i, m.tree.clone()))
            .collect();
        trees.sort_by_key(|(_, tree)| tree.git_dir != tree.common_git_dir);
        if let Some(request) = self
            .overview
            .repos
            .get_mut(&key)
            .and_then(|repo| repo.request.take())
        {
            request.store(true, Ordering::Release);
        }
        if !self.dashboard || trees.is_empty() {
            self.overview.repos.remove(&key);
            return;
        }
        let flag = Arc::<AtomicBool>::default();
        self.overview.repos.entry(key.clone()).or_default().request = Some(flag.clone());
        let read_flag = flag.clone();
        let executor = cx.background_executor().clone();
        let job = executor.clone().spawn(async move {
            executor.timer(Duration::from_millis(70)).await;
            if read_flag.load(Ordering::Acquire) {
                None
            } else {
                Some(RepoActivity::read(trees, &read_flag))
            }
        });
        cx.spawn(async move |view, cx| {
            let result = job.await;
            let _ = view.update(cx, |this, cx| {
                if let Some(repo) = this.overview.repos.get_mut(&key)
                    && repo
                        .request
                        .as_ref()
                        .is_some_and(|request| Arc::ptr_eq(request, &flag))
                {
                    repo.request = None;
                    repo.data = result;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn dashboard_panel(&self, w: &Window, cx: &Context<Self>) -> AnyElement {
        if self.batch.visible {
            return self.batch_panel(cx).into_any_element();
        }
        let wide = w.viewport_size().width >= px(1000.);
        let mut rows: Vec<_> = self
            .members
            .iter()
            .enumerate()
            .filter(|(_, member)| member.present)
            .map(|(index, member)| Row {
                index,
                member,
                detail: self
                    .overview
                    .repos
                    .get(&member.tree.common_git_dir)
                    .and_then(|repo| repo.data.as_ref())
                    .and_then(|repo| repo.worktrees.get(&index)),
            })
            .collect();
        rows.sort_by(|a, b| (a.priority(), &a.member.name).cmp(&(b.priority(), &b.member.name)));
        let search = self.overview.search.read(cx).value().trim().to_lowercase();
        let visible: Vec<_> = rows
            .iter()
            .filter(|row| self.overview.filter.matches(row) && row.matches_search(&search))
            .collect();
        let header = self.dashboard_header(&rows, cx);
        let worktrees = self.dashboard_worktrees(&visible, rows.len(), wide, cx);
        let activity = div()
            .flex()
            .flex_col()
            .flex_none()
            .bg(cx.theme().sidebar)
            .border_color(cx.theme().border)
            .when(wide, |d| d.w(px(340.)).border_l_1().min_h_0())
            .when(!wide, |d| {
                d.border_t_1()
                    .h((w.viewport_size().height - px(75.)).max(px(200.)))
            })
            .child(self.dashboard_activity(cx));
        let page = div()
            .id("dashboard-page")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(header);
        if wide {
            page.child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(worktrees)
                    .child(activity),
            )
            .into_any_element()
        } else {
            page.overflow_y_scroll()
                .track_scroll(&self.overview.page_scroll)
                .child(worktrees)
                .child(activity)
                .vertical_scrollbar(&self.overview.page_scroll)
                .into_any_element()
        }
    }

    fn dashboard_header(&self, rows: &[Row<'_>], cx: &Context<Self>) -> Div {
        let changed: usize = rows.iter().map(|row| row.member.outline.file_count()).sum();
        let totals = ToggleGroup::new("dashboard-summary-filters")
            .aria_label(message("dashboard"))
            .flex()
            .gap_2()
            .children(Filter::OPTIONS.map(|(filter, key)| {
                let count = rows
                    .iter()
                    .filter(|row| filter.matches(row))
                    .count()
                    .to_string();
                let label = message(key);
                let selected = self.overview.filter == filter;
                Button::new(key)
                    .flex_1()
                    .min_w_0()
                    .h(px(66.))
                    .px_2()
                    .selected(selected)
                    .toggled(selected)
                    .accessibility_label(format!("{label} · {count}"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .min_w_0()
                            .w_full()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(24.))
                                    .line_height(px(26.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .when(filter == Filter::Attention && count != "0", |d| {
                                        d.text_color(cx.theme().danger_foreground)
                                    })
                                    .child(count),
                            )
                            .child(div().text_xs().w_full().truncate().child(label)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.overview.filter = filter;
                        this.overview.rewind_list();
                        cx.notify();
                    }))
            }));
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .bg(cx.theme().muted)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id("dashboard-title")
                            .role(Role::Heading)
                            .aria_level(1)
                            .min_w_0()
                            .truncate()
                            .text_size(px(21.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.name()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .items_end()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("dashboard_files", count = changed).into_owned()),
                    ),
            )
            .child(totals)
    }

    fn dashboard_worktrees(
        &self,
        visible: &[&Row<'_>],
        total: usize,
        wide: bool,
        cx: &Context<Self>,
    ) -> Div {
        let selected = self.overview.selected.len();
        let shown: Vec<_> = visible.iter().map(|row| row.index).collect();
        let shown_selected = shown
            .iter()
            .filter(|i| self.overview.selected.contains(i))
            .count();
        let batch_owner = cx.entity().downgrade();
        let visibility = t!("dashboard_showing", shown = visible.len(), total = total).into_owned();
        let toolbar = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .pb_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .justify_between()
                    .flex_wrap()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_sm()
                                    .child(message("dashboard_worktrees")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(visibility),
                            ),
                    )
                    .child(
                        Input::new(&self.overview.search)
                            .small()
                            .prefix(Icon::new(IconName::Search).small())
                            .aria_label(message("dashboard_search"))
                            .w(px(240.)),
                    ),
            )
            .when(!wide || total > 0 || self.batch.has_queue(), |d| {
                d.child(
                    Toolbar::new("dashboard-worktree-actions")
                        .aria_label(message("dashboard_worktrees"))
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Checkbox::new("dashboard-select-shown")
                                .small()
                                .label(message("dashboard_select_shown"))
                                .accessibility_label(message("dashboard_select_shown"))
                                .disabled(shown.is_empty())
                                .checked(shown_selected > 0 && shown_selected == shown.len())
                                .indeterminate(shown_selected > 0 && shown_selected < shown.len())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let present = shown
                                        .iter()
                                        .copied()
                                        .filter(|&i| this.members.get(i).is_some_and(|m| m.present))
                                        .collect::<Vec<_>>();
                                    toggle_visible_selection(&mut this.overview.selected, &present);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("dashboard-batch-selected")
                                .small()
                                .label(
                                    t!("dashboard_batch_selected", count = selected).into_owned(),
                                )
                                .icon(IconName::ChevronDown)
                                .disabled(
                                    selected == 0 || self.batch.running() || self.batch.preparing(),
                                )
                                .on_click(|_, _, _| {})
                                .dropdown_menu(move |mut menu, _, _| {
                                    for action in BatchAction::ALL {
                                        let owner = batch_owner.clone();
                                        menu =
                                            menu.item(PopupMenuItem::new(action.name()).on_click(
                                                move |_, _, cx| {
                                                    let _ = owner.update(cx, |this, cx| {
                                                        this.prepare_selected_batch(action, cx)
                                                    });
                                                },
                                            ));
                                    }
                                    menu
                                }),
                        )
                        .when(self.batch.has_queue(), |d| {
                            d.child(
                                Button::new("dashboard-batch-queue-open")
                                    .small()
                                    .ghost()
                                    .label(message("dashboard_batch_view"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.batch.visible = true;
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(selected > 0 && !self.batch.running(), |d| {
                            d.child(
                                Button::new("dashboard-clear-selection")
                                    .small()
                                    .ghost()
                                    .label(message("dashboard_clear_selection"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.overview.selected.clear();
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(!wide, |d| {
                            d.child(
                                Button::new("dashboard-jump-activity")
                                    .small()
                                    .ghost()
                                    .icon(assets::IconName::Clock)
                                    .label(message("dashboard_activity"))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.overview.page_scroll.scroll_to_item(2);
                                        w.focus(&this.overview.activity_focus, cx);
                                        cx.notify();
                                    })),
                            )
                        }),
                )
            });
        let mut list = div()
            .id("dashboard-worktrees")
            .flex()
            .flex_col()
            .when(wide, |d| {
                d.flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.overview.list_scroll)
            })
            .when(!wide, |d| d.flex_none());
        if visible.is_empty() {
            let empty = if total == 0 && self.skipped.is_none() {
                panel_feedback(Some(message("scanning")), None).into_any_element()
            } else {
                let key = if total > 0 {
                    "dashboard_no_matches"
                } else if self.skipped == Some(0) {
                    "no_repos"
                } else {
                    "no_readable_repos"
                };
                Label::new(message(key))
                    .text_color(cx.theme().muted_foreground)
                    .into_any_element()
            };
            list = list.child(div().py_4().child(empty)).when(
                total == 0 && self.skipped.is_some(),
                |list| {
                    list.child(
                        Button::new("dashboard-open-project")
                            .icon(IconName::FolderOpen)
                            .label(message("find_repos"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenProject))),
                    )
                },
            );
        } else {
            list = list.children(
                visible
                    .iter()
                    .map(|row| self.dashboard_worktree(row, wide, cx)),
            );
        }
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .p_3()
            .when(wide, |column| column.flex_1().min_h_0())
            .when(!wide, |column| column.flex_none())
            .child(toolbar)
            .child(list.when(wide, |list| {
                list.vertical_scrollbar(&self.overview.list_scroll)
            }))
    }

    fn dashboard_worktree(
        &self,
        row: &Row<'_>,
        wide: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let i = row.index;
        let m = row.member;
        let selected = self.overview.selected.contains(&i);
        let path = dunce::simplified(&m.tree.root_path).display().to_string();
        let branch = m.changes.as_ref().map(|s| {
            if s.branch() == "(detached)" {
                message("detached")
            } else {
                s.branch().to_string_lossy().into_owned().into()
            }
        });
        let (sync, upstream) = sync_text(row.sync());
        let attention = Filter::Attention.matches(row);
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger_foreground;
        let identity = div()
            .flex()
            .flex_col()
            .min_w_0()
            .flex_1()
            .items_start()
            .child(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .truncate()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(m.name.clone()),
                    )
                    .when_some(branch.clone(), |d, branch| {
                        d.child(
                            div()
                                .truncate()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted)
                                .child(branch),
                        )
                    }),
            )
            .child(
                div()
                    .truncate()
                    .w_full()
                    .text_xs()
                    .text_color(muted)
                    .child(path.clone()),
            );
        let action = t!("dashboard_open_changes", target = &m.name).into_owned();
        let target_label = format!("{action} · {} · {path}", branch.unwrap_or_default());
        let target = Button::new(("dashboard-worktree", i))
            .ghost()
            .flex_1()
            .min_w_0()
            .h(px(44.))
            .px_1()
            .disabled(m.changes.is_none())
            .child(identity)
            .child(Icon::new(IconName::ArrowRight).small().flex_shrink_0())
            .accessibility_label(target_label.clone())
            .tooltip(target_label)
            .on_click(cx.listener(move |this, _, w, cx| {
                if this
                    .members
                    .get(i)
                    .is_some_and(|m| m.present && m.changes.is_some())
                {
                    this.select_scope(Some(i), ScopeDestination::ChangesSummary, w, cx);
                }
            }));
        let mut metadata = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_x_3()
            .gap_y_1()
            .text_xs()
            .text_color(muted);
        if let Some(counts) = &m.counts {
            metadata =
                metadata
                    .child(t!("dashboard_staged", count = counts.staged).into_owned())
                    .child(t!("dashboard_unstaged", count = counts.unstaged).into_owned())
                    .child(t!("dashboard_untracked", count = counts.untracked).into_owned())
                    .when(counts.conflicts > 0, |d| {
                        d.child(div().text_color(danger).child(
                            t!("dashboard_conflicts", count = counts.conflicts).into_owned(),
                        ))
                    })
                    .when(matches!(counts.operation, Ok(true)), |d| {
                        d.child(
                            div()
                                .text_color(danger)
                                .child(message("dashboard_operation")),
                        )
                    });
        } else {
            metadata = metadata.child(
                Label::new(message(if m.error.is_some() {
                    "folder_unavailable"
                } else {
                    "git_loading"
                }))
                .text_xs()
                .text_color(muted),
            );
        }
        let sync_problem = matches!(row.sync(), Some(Ok(SyncStatus::Missing(_)) | Err(_)));
        let sync_hint = upstream.unwrap_or_else(|| message("dashboard_sync_local").to_string());
        let sync_color = if sync_problem {
            danger
        } else if Filter::Sync.matches(row) {
            cx.theme().link
        } else {
            muted
        };
        metadata = metadata.child(
            div()
                .id(("dashboard-sync", i))
                .child(
                    Tag::secondary()
                        .small()
                        .border_0()
                        .px_2()
                        .rounded_sm()
                        .text_xs()
                        .text_color(sync_color)
                        .bg(cx.theme().muted)
                        .child(sync),
                )
                .tooltip(move |w, cx| Tooltip::new(sync_hint.clone()).build(w, cx)),
        );
        let errors = [
            m.error.clone(),
            m.monitor_error.clone(),
            m.counts
                .as_ref()
                .and_then(|counts| counts.operation.as_ref().err())
                .map(ToString::to_string),
            row.sync()
                .and_then(|sync| sync.as_ref().err())
                .map(ToString::to_string),
        ];
        let metadata = div()
            .h(px(44.))
            .min_w_0()
            .flex_none()
            .when(wide, |d| d.w(px(345.)))
            .when(!wide, |d| d.pl(px(25.)))
            .child(metadata)
            .when(attention, |d| {
                d.children(errors.into_iter().flatten().enumerate().map(|(n, error)| {
                    Label::new(error)
                        .id(("dashboard-error", n))
                        .text_xs()
                        .text_color(danger)
                }))
            })
            .overflow_y_scrollbar()
            .id(("dashboard-metadata", i));
        let entry = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(
                Checkbox::new(("dashboard-select", i))
                    .small()
                    .checked(selected)
                    .accessibility_label(t!("dashboard_select", target = &m.name).into_owned())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.overview.selected.remove(&i)
                            && this.members.get(i).is_some_and(|m| m.present)
                        {
                            this.overview.selected.insert(i);
                        }
                        cx.notify();
                    })),
            )
            .child(target);
        let content = if wide {
            div()
                .flex()
                .items_center()
                .gap_3()
                .py_1()
                .child(entry)
                .child(metadata)
        } else {
            div().flex().flex_col().pb_2().child(entry).child(metadata)
        };
        let row = div()
            .id(("dashboard-row", i))
            .flex_none()
            .border_t_1()
            .border_color(cx.theme().border)
            .flex()
            .flex_col()
            .px_2()
            .when(selected, |d| d.bg(cx.theme().sidebar_accent))
            .child(content);
        let tree = m.tree.clone();
        let view = cx.entity().downgrade();
        let can_view_changes = m.changes.is_some();
        attach(row, move |menu, _, _| {
            let files = tree.clone();
            let changes = tree.clone();
            menu.item(target_item(
                message("menu_open_files"),
                true,
                view.clone(),
                move |this, w, cx| {
                    if !this.members.iter().any(|m| m.present && m.tree == files) {
                        return false;
                    }
                    this.open_files_target(&files.root_path, None, w, cx);
                    true
                },
            ))
            .item(target_item(
                message("changes"),
                can_view_changes,
                view.clone(),
                move |this, w, cx| {
                    let Some(owner) = this
                        .members
                        .iter()
                        .position(|m| m.present && m.tree == changes && m.changes.is_some())
                    else {
                        return false;
                    };
                    this.select_scope(Some(owner), ScopeDestination::ChangesSummary, w, cx);
                    true
                },
            ))
            .item(copy_item(
                message("menu_copy_path"),
                dunce::simplified(&tree.root_path).display().to_string(),
            ))
        })
    }

    fn dashboard_activity(&self, cx: &Context<Self>) -> Div {
        let filter = self.overview.activity_filter;
        let mut activities = Vec::new();
        let mut errors = Vec::new();
        let mut loading = self.skipped.is_none();
        let repos: BTreeSet<_> = self
            .members
            .iter()
            .filter(|m| m.present)
            .map(|m| &m.tree.common_git_dir)
            .collect();
        let batches = self.batch_activity.read(cx);
        for key in repos {
            if let Some(entries) = batches.repos.get(key) {
                activities.extend(entries.values().flatten().map(Activity::Batch));
            }
            let overview = self.overview.repos.get(key);
            loading |= overview.is_none_or(|repo| repo.request.is_some());
            let Some(data) = overview.and_then(|repo| repo.data.as_ref()) else {
                continue;
            };
            match &data.commits {
                Ok((i, commits)) if self.members[*i].present => {
                    activities.extend(commits.iter().map(|entry| {
                        let owner = data
                            .worktrees
                            .iter()
                            .find_map(|(&owner, data)| {
                                (self.members[owner].present
                                    && data.detached.as_deref() == Some(&entry.id))
                                .then_some(owner)
                            })
                            .unwrap_or(*i);
                        Activity::Commit(owner, entry)
                    }));
                }
                Ok(_) => {}
                Err(e) if matches!(filter, ActivityFilter::All | ActivityFilter::Commit) => {
                    errors.push(e.to_string());
                }
                Err(_) => {}
            }
            for (i, tree) in &data.worktrees {
                if !self.members[*i].present {
                    continue;
                }
                match &tree.operations {
                    Ok(entries) => activities
                        .extend(entries.iter().map(|entry| Activity::Operation(*i, entry))),
                    Err(e) if matches!(filter, ActivityFilter::All | ActivityFilter::Operation) => {
                        errors.push(e.to_string());
                    }
                    Err(_) => {}
                }
            }
        }
        activities.retain(|entry| filter == ActivityFilter::All || filter == entry.kind());
        activities.sort_by_key(|entry| std::cmp::Reverse(entry.time()));
        activities.truncate(ACTIVITY_LIMIT);
        let muted = cx.theme().muted_foreground;
        let controls = ToggleGroup::new("dashboard-activity-filters")
            .aria_label(message("dashboard_activity"))
            .flex()
            .flex_wrap()
            .gap_1()
            .children(
                [
                    (ActivityFilter::All, "dashboard_activity_all"),
                    (ActivityFilter::Commit, "dashboard_activity_commits"),
                    (ActivityFilter::Operation, "dashboard_activity_operations"),
                    (ActivityFilter::Batch(BatchAction::Fetch), "Fetch"),
                    (ActivityFilter::Batch(BatchAction::Pull), "Pull"),
                    (ActivityFilter::Batch(BatchAction::Push), "Push"),
                ]
                .map(|(value, key)| {
                    Button::new((ElementId::from("dashboard-activity-filter"), key))
                        .small()
                        .label(if matches!(value, ActivityFilter::Batch(_)) {
                            key.into()
                        } else {
                            message(key)
                        })
                        .selected(filter == value)
                        .toggled(filter == value)
                        .when(value == ActivityFilter::All, |button| {
                            button.track_focus(&self.overview.activity_focus)
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.overview.activity_filter = value;
                            this.overview
                                .activity_scroll
                                .set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        }))
                }),
            );
        let activity_title = message("dashboard_activity");
        let header = div()
            .flex()
            .flex_col()
            .flex_none()
            .p_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id("dashboard-activity-title")
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(activity_title.clone())
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(activity_title),
            )
            .child(controls);
        let items = div()
            .id("dashboard-activity-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .p_3()
            .gap_2()
            .overflow_y_scroll()
            .track_scroll(&self.overview.activity_scroll)
            .when(!errors.is_empty(), |d| {
                let details = errors.join("\n");
                d.child(
                    div()
                        .id("dashboard-activity-errors")
                        .child(
                            Label::new(message("dashboard_activity_error"))
                                .text_xs()
                                .text_color(cx.theme().danger_foreground),
                        )
                        .tooltip(move |w, cx| Tooltip::new(details.clone()).build(w, cx)),
                )
            })
            .when(activities.is_empty(), |d| {
                let state = if loading && !matches!(filter, ActivityFilter::Batch(_)) {
                    panel_feedback(Some(message("history_loading")), None).into_any_element()
                } else {
                    Label::new(message("dashboard_activity_empty"))
                        .text_sm()
                        .text_color(muted)
                        .into_any_element()
                };
                d.child(div().py_4().child(state))
            })
            .children(
                activities
                    .into_iter()
                    .enumerate()
                    .map(|(n, entry)| self.dashboard_activity_row(n, entry, cx)),
            )
            .vertical_scrollbar(&self.overview.activity_scroll);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(items)
    }

    fn dashboard_activity_row(
        &self,
        n: usize,
        entry: Activity<'_>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (seconds, nanos) = entry.time();
        let time = jiff::Timestamp::new(seconds, nanos)
            .map(|value| {
                value
                    .to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime("%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        let (icon, kind, title, subtitle, target, details) = match entry {
            Activity::Commit(i, c) => (
                assets::IconName::GitCommitHorizontal,
                message("dashboard_activity_commit"),
                c.subject.clone(),
                format!("{} · {}", self.members[i].name, c.author),
                Some((i, c.id.clone())),
                Some(c.id.clone()),
            ),
            Activity::Operation(i, op) => (
                assets::IconName::Clock,
                message("dashboard_activity_operation"),
                op.subject.clone(),
                self.members[i].name.clone(),
                Some((i, op.id.clone())),
                Some(op.id.clone()),
            ),
            Activity::Batch(event) => (
                assets::IconName::Download,
                event.action.name().into(),
                batch_message(
                    if event.result.is_ok() {
                        "dashboard_batch_success"
                    } else {
                        "dashboard_batch_failed"
                    },
                    event.action,
                )
                .to_string(),
                event.remote.to_string_lossy().into_owned(),
                None,
                Some(
                    event
                        .paths
                        .iter()
                        .map(|p| dunce::simplified(p).display().to_string())
                        .chain(
                            event
                                .result
                                .as_ref()
                                .err()
                                .map(|error| super::batch::failure(error)),
                        )
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
            ),
        };
        let mut label = format!("{kind} · {title} · {subtitle} · {time}");
        if let Some(details) = details {
            label.push('\n');
            label.push_str(&details);
        }
        let muted = cx.theme().muted_foreground;
        let row = div()
            .w_full()
            .min_w_0()
            .flex()
            .items_start()
            .gap_2()
            .child(Icon::new(icon).small().flex_shrink_0().text_color(muted))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .flex_1()
                    .items_start()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .w_full()
                            .gap_2()
                            .text_xs()
                            .text_color(muted)
                            .child(kind)
                            .child(time),
                    )
                    .child(
                        div()
                            .truncate()
                            .w_full()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(title),
                    )
                    .child(
                        div()
                            .truncate()
                            .w_full()
                            .text_xs()
                            .text_color(muted)
                            .child(subtitle),
                    ),
            );
        if let Some((i, oid)) = target {
            let reopen = oid.clone();
            let button = Button::new(("dashboard-event", n))
                .ghost()
                .flex_none()
                .w_full()
                .h(px(58.))
                .px_1()
                .child(row)
                .accessibility_label(label.clone())
                .tooltip(label)
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.open_activity_commit(i, reopen.clone(), w, cx);
                }));
            let tree = self.members[i].tree.clone();
            let view = cx.entity().downgrade();
            attach(button, move |menu, _, _| {
                let tree = tree.clone();
                let id = oid.clone();
                menu.item(target_item(
                    message("inspect_details"),
                    true,
                    view.clone(),
                    move |this, w, cx| {
                        let Some(owner) = this
                            .members
                            .iter()
                            .position(|m| m.present && m.tree == tree)
                        else {
                            return false;
                        };
                        this.open_activity_commit(owner, id.clone(), w, cx);
                        true
                    },
                ))
                .item(copy_item(message("menu_copy_commit"), oid.clone()))
            })
            .into_any_element()
        } else {
            div()
                .id(("dashboard-event", n))
                .flex_none()
                .w_full()
                .px_1()
                .py_1()
                .tooltip(move |w, cx| Tooltip::new(label.clone()).build(w, cx))
                .child(row)
                .into_any_element()
        }
    }
}

fn toggle_visible_selection(selected: &mut BTreeSet<usize>, visible: &[usize]) {
    if visible.iter().all(|row| selected.contains(row)) {
        for row in visible {
            selected.remove(row);
        }
    } else {
        selected.extend(visible.iter().copied());
    }
}

fn sync_text(sync: Option<&Result<SyncStatus, GitError>>) -> (SharedString, Option<String>) {
    match sync {
        None => (message("dashboard_sync_loading"), None),
        Some(Err(_)) => (message("dashboard_sync_error"), None),
        Some(Ok(SyncStatus::NoUpstream)) => (message("dashboard_sync_no_upstream"), None),
        Some(Ok(SyncStatus::Missing(reference))) => (
            message("dashboard_sync_missing"),
            reference
                .as_ref()
                .map(|name| name.to_string_lossy().into_owned()),
        ),
        Some(Ok(SyncStatus::Compared {
            upstream,
            ahead,
            behind,
        })) => {
            let label = match (*ahead, *behind) {
                (0, 0) => message("dashboard_sync_current"),
                (_, 0) => t!("dashboard_sync_ahead", count = ahead)
                    .into_owned()
                    .into(),
                (0, _) => t!("dashboard_sync_behind", count = behind)
                    .into_owned()
                    .into(),
                _ => t!("dashboard_sync_diverged", ahead = ahead, behind = behind)
                    .into_owned()
                    .into(),
            };
            (label, Some(upstream.to_string_lossy().into_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::toggle_visible_selection;
    use std::collections::BTreeSet;

    #[test]
    fn selecting_visible_rows_preserves_hidden_selections() {
        let mut selected = BTreeSet::from([2, 10]);
        toggle_visible_selection(&mut selected, &[1, 2, 3]);
        assert_eq!(selected, BTreeSet::from([1, 2, 3, 10]));
        toggle_visible_selection(&mut selected, &[1, 2, 3]);
        assert_eq!(selected, BTreeSet::from([10]));
    }
}
