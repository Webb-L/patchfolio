use super::*;
use crate::git::history::{Commit, HistoryPager, HistoryQuery, Reference};
use crate::git::operations::ResetMode;
use crate::ui::conflicts::HistoryAction;
use crate::ui::context_menu::{self, attach, copy_item, target_item};
use crate::ui::{
    LatestGitRead,
    author_avatar::AuthorAvatar,
    diff::{DiffEvent, OpenRangeDiffCommit, RangeDiffView},
    history::{graph, timestamp},
};
use gpui_kit::base::Toolbar;
use gpui_kit::component::{
    Disableable, Selectable,
    input::Input,
    list::ListItem,
    menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    scroll::ScrollableElement,
    separator::Separator,
    tag::Tag,
};
use std::{cmp::Reverse, collections::BinaryHeap, ops::Range};

mod notes;
use notes::NotesView;

const PAGE: usize = 128;
const COMMIT_ACTIONS: [HistoryAction; 3] = [
    HistoryAction::CherryPick,
    HistoryAction::Revert,
    HistoryAction::Reset(ResetMode::Mixed),
];

#[derive(Default)]
pub(super) struct RepoLog {
    query: Option<Arc<HistoryQuery>>,
    pager: Option<HistoryPager>,
    filter: HistoryFilter,
    pub(super) refs: Vec<Reference>,
    labels: HashMap<String, String>,
    pub(super) rows: Vec<Commit>,
    done: bool,
    request: LatestGitRead,
    error: Option<String>,
    range_diff: Option<Entity<RangeDiffView>>,
    notes: HashMap<String, Entity<NotesView>>,
}
impl RepoLog {
    pub(super) fn invalidate_snapshot(&mut self) {
        self.cancel();
        self.query = None;
    }

    fn is_current(&self, filter: &HistoryFilter) -> bool {
        self.query.is_some() && &self.filter == filter
    }

    pub(super) fn cancel(&mut self) {
        self.pager = None;
        self.request.cancel();
    }

    fn clear(&mut self) {
        *self = Self {
            range_diff: self.range_diff.take(),
            notes: std::mem::take(&mut self.notes),
            ..Self::default()
        };
    }
}
#[derive(Default)]
pub(super) struct Timeline {
    rows: Vec<(usize, usize)>,
    graph: Graph,
    more: Option<(usize, usize)>,
    pending: BinaryHeap<(i64, Reverse<usize>, usize)>,
    stores: Vec<usize>,
    seen: HashSet<(usize, String)>,
}

impl Timeline {
    fn build(members: &[Member], scope: Option<usize>) -> Self {
        let mut timeline = Self {
            stores: vec![0; members.len()],
            ..Self::default()
        };
        let mut stores = HashMap::new();
        for (i, m) in members
            .iter()
            .enumerate()
            .filter(|(i, m)| m.present && scope.is_none_or(|owner| owner == *i))
        {
            let n = stores.len();
            timeline.stores[i] = *stores.entry(&m.tree.common_git_dir).or_insert(n);
            if let Some(c) = m.log.rows.first() {
                timeline.pending.push((c.timestamp, Reverse(i), 0));
            }
        }
        timeline.drain(members);
        timeline
    }

    fn resume(&mut self, members: &[Member], owner: usize) -> bool {
        let Some((_, offset)) = self.more.filter(|(i, _)| *i == owner) else {
            return false;
        };
        self.more = None;
        self.enqueue(owner, offset, &members[owner]);
        self.drain(members);
        true
    }

    fn enqueue(&mut self, owner: usize, offset: usize, member: &Member) {
        if let Some(next) = member.log.rows.get(offset) {
            self.pending.push((next.timestamp, Reverse(owner), offset));
        } else if !member.log.done {
            // A later row from this source may precede any of the other pending rows.
            self.more = Some((owner, offset));
        }
    }

    fn drain(&mut self, members: &[Member]) {
        while self.more.is_none()
            && let Some((_, Reverse(i), offset)) = self.pending.pop()
        {
            let member = &members[i];
            let c = &member.log.rows[offset];
            let store = self.stores[i];
            if self.seen.insert((store, c.id.clone())) {
                // An object ID from another object database must never acquire this row's edges.
                self.graph.append(
                    &format!("{store}/{}", c.id),
                    &c.parents
                        .iter()
                        .map(|p| format!("{store}/{p}"))
                        .collect::<Vec<_>>(),
                );
                self.rows.push((i, offset));
            }
            self.enqueue(i, offset + 1, member);
        }
    }
}

impl FolderView {
    pub(super) fn dismiss_diff(&mut self) {
        self.selected = None;
        self.compare_base = None;
        self.diff = None;
        self.expanded = false;
    }
    pub(super) fn rebuild_log(&mut self) {
        self.timeline = Timeline::build(&self.members, self.scope);
        self.log_cursor = self
            .log_cursor
            .min(self.timeline.rows.len().saturating_sub(1));
    }
    pub(super) fn invalidate_log(&mut self, i: usize, cx: &mut Context<Self>) {
        self.invalidate_saved_scopes(i, true);
        if self.entry == Entry::History {
            self.members[i].log.invalidate_snapshot();
            self.load_history(i, true, cx);
        } else {
            let rebuild =
                self.scope.is_none_or(|owner| owner == i) && !self.members[i].log.rows.is_empty();
            self.members[i].log.clear();
            if rebuild {
                self.rebuild_log();
            }
        }
    }
    pub(super) fn ensure_history(&mut self, cx: &mut Context<Self>) {
        for i in 0..self.members.len() {
            let m = &self.members[i];
            if m.present && !m.log.is_current(&self.filter) && !m.log.request.pending() {
                self.load_history(i, true, cx);
            }
        }
    }
    pub(super) fn reset_history(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.scope {
            self.ensure_diff(i, cx);
            if let Some((_, diff)) = &self.diff {
                diff.update(cx, |v, cx| v.clear(cx));
            }
            self.selected = None;
            self.compare_base = None;
            self.expanded = false;
        } else {
            self.dismiss_diff();
        }

        for m in &mut self.members {
            let refs = std::mem::take(&mut m.log.refs);
            m.log.clear();
            m.log.refs = refs;
        }
        self.rebuild_log();
        self.log_scroll.scroll_to_item(0, ScrollStrategy::Top);
        if self.entry == Entry::History {
            self.ensure_history(cx);
        }
        cx.notify();
    }
    pub(super) fn stop_history_paging(&mut self, keep: Option<usize>) {
        for (i, member) in self.members.iter_mut().enumerate() {
            if keep != Some(i) && member.log.pager.is_some() {
                member.log.cancel();
            }
        }
    }

    pub(super) fn load_history(&mut self, i: usize, reset: bool, cx: &mut Context<Self>) {
        let m = &mut self.members[i];
        if !m.present || m.waiting_for_watch || self.scope.is_some_and(|owner| owner != i) {
            return;
        }
        if reset {
            m.log.invalidate_snapshot();
        } else if m.log.done || m.log.request.pending() || !m.log.is_current(&self.filter) {
            return;
        }
        let tree = m.tree.clone();
        let offset = if reset { 0 } else { m.log.rows.len() };
        let size = if reset {
            m.log.rows.len().max(PAGE)
        } else {
            offset.clamp(PAGE, 1024)
        };
        let query = if reset { None } else { m.log.query.clone() };
        let requested_filter = self.filter.clone();
        let mut filter = self.filter.clone();
        let refs = std::mem::take(&mut filter.refs);
        let flag = m.log.request.start();
        let cancel = flag.clone();
        let receive = query.as_ref().and_then(|query| {
            self.stop_history_paging(Some(i));
            let pager = &mut self.members[i].log.pager;
            let page = pager.as_mut().and_then(|pager| pager.read(offset, size));
            page.or_else(|| {
                *pager = HistoryPager::start(query.clone(), offset).ok();
                pager.as_mut()?.read(offset, size)
            })
        });
        let job = cx.background_executor().spawn(async move {
            let query = match query {
                Some(q) => q,
                None => {
                    let mut q = HistoryQuery::resolve(&tree, filter, 0, &cancel)?;
                    if !refs.is_empty() {
                        q.select_references(&refs);
                    }
                    Arc::new(q)
                }
            };
            let rows = if let Some(receive) = receive
                && let Ok(result) = receive.recv().await
            {
                result?
            } else {
                query.page(offset, size, &cancel)?
            };
            Ok::<_, crate::git::GitError>((query, rows))
        });
        cx.spawn(async move |view, cx| {
            let result = job.await;
            let _ = view.update(cx, |this, cx| {
                let log = &mut this.members[i].log;
                if !log.request.finish(&flag) {
                    return;
                }
                match result {
                    Ok((q, rows)) => {
                        log.done = rows.len() < size;
                        if log.done {
                            log.pager = None;
                        }
                        log.error = None;
                        if reset {
                            log.rows.clear();
                            log.refs = q.references().to_vec();
                            log.labels.clear();
                            for r in &log.refs {
                                let label = log.labels.entry(r.commit_id.clone()).or_default();
                                if !label.is_empty() {
                                    label.push_str(", ");
                                }
                                let name = r.name.to_string_lossy();
                                label.push_str(
                                    name.strip_prefix("refs/heads/")
                                        .or_else(|| name.strip_prefix("refs/tags/"))
                                        .or_else(|| name.strip_prefix("refs/remotes/"))
                                        .unwrap_or(&name),
                                );
                            }
                        }
                        log.query = Some(q);
                        log.filter = requested_filter;
                        this.filters
                            .authors
                            .extend(rows.iter().map(|c| c.author.clone()));
                        log.rows.extend(rows);
                    }
                    Err(e) => {
                        log.pager = None;
                        log.error = Some(e.to_string());
                        log.done = true;
                    }
                }
                if reset || !this.timeline.resume(&this.members, i) {
                    this.rebuild_log();
                }
                if reset {
                    this.rebuild_refs(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn ensure_diff(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.diff.as_ref().is_none_or(|(owner, _)| *owner != i) {
            let tree = self.members[i].tree.clone();
            let diff = cx.new(|cx| DiffView::new(tree, cx));
            cx.subscribe(&diff, move |this, emitter, event: &DiffEvent, cx| {
                if this.diff.as_ref().is_none_or(|(_, d)| d != &emitter) {
                    return;
                }
                match event {
                    DiffEvent::Expanded(v) => this.expanded = *v,
                    DiffEvent::Swapped if this.compare_base.is_some() => {
                        std::mem::swap(&mut this.compare_base, &mut this.selected)
                    }
                    DiffEvent::ExitComparison => {
                        this.compare_base = None;
                        if let Some((_, id)) = &this.selected {
                            emitter.update(cx, |v, cx| v.set_commits(id, None, cx));
                        }
                    }
                    DiffEvent::EditedEndpoints => {
                        this.compare_base = None;
                        this.selected = None;
                    }
                    DiffEvent::OpenCommit(id) if this.members.get(i).is_some_and(|m| m.present) => {
                        this.show_commit_detail(i, id.clone(), None, cx);
                    }
                    _ => (),
                }
                cx.notify();
            })
            .detach();
            self.diff = Some((i, diff));
        }
    }
    fn select_commit(&mut self, row: usize, compare: bool, cx: &mut Context<Self>) {
        let Some(&(i, n)) = self.timeline.rows.get(row) else {
            return;
        };
        let oid = self.members[i].log.rows[n].id.clone();
        let base = if compare { self.selected.clone() } else { None };
        if let Some((other, _)) = &base
            && self.members[*other].tree.common_git_dir != self.members[i].tree.common_git_dir
        {
            self.notice = Some(message("folder_same_repo").to_string());
            cx.notify();
            return;
        }
        self.log_cursor = row;
        self.show_commit_detail(i, oid, base, cx);
    }

    fn commit_row(&self, tree: &Worktree, id: &str) -> Option<(usize, usize)> {
        self.timeline
            .rows
            .iter()
            .enumerate()
            .find_map(|(row, &(owner, n))| {
                let member = self.members.get(owner)?;
                (member.present && member.tree == *tree && member.log.rows.get(n)?.id == id)
                    .then_some((row, owner))
            })
    }

    fn commit_menu(
        mut menu: PopupMenu,
        view: WeakEntity<Self>,
        tree: &Worktree,
        id: &str,
        cx: &App,
    ) -> PopupMenu {
        let Some(owner) = view.upgrade() else {
            return menu;
        };
        let this = owner.read(cx);
        let exists = this.commit_row(tree, id).is_some();
        let compare = this.selected.as_ref().is_some_and(|(owner, selected)| {
            selected != id
                && this.members[*owner].present
                && this.members[*owner].tree.common_git_dir == tree.common_git_dir
        });
        for (label, compare_mode, enabled) in [
            ("inspect_details", false, exists),
            ("history_compare", true, exists && compare),
        ] {
            let tree = tree.clone();
            let id = id.to_owned();
            menu = menu.item(target_item(
                message(label),
                enabled,
                view.clone(),
                move |this, _, cx| {
                    let Some((row, _)) = this.commit_row(&tree, &id) else {
                        return false;
                    };
                    if compare_mode
                        && !this.selected.as_ref().is_some_and(|(owner, selected)| {
                            selected != &id
                                && this.members[*owner].present
                                && this.members[*owner].tree.common_git_dir == tree.common_git_dir
                        })
                    {
                        return false;
                    }
                    this.select_commit(row, compare_mode, cx);
                    true
                },
            ));
        }
        menu = menu.item(copy_item(message("menu_copy_commit"), id));
        for action in COMMIT_ACTIONS {
            let tree = tree.clone();
            let id = id.to_owned();
            menu = menu.item(target_item(
                message(action.key()),
                exists && this.compare_base.is_none(),
                view.clone(),
                move |this, _, cx| {
                    if this.compare_base.is_some() || this.commit_row(&tree, &id).is_none() {
                        return false;
                    }
                    let mut request = OpenOperations::new(tree.clone());
                    request.seed = Some((action, id.clone().into()));
                    cx.emit(request);
                    true
                },
            ));
        }
        menu
    }

    pub(super) fn open_activity_commit(
        &mut self,
        i: usize,
        oid: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.members.get(i).is_some_and(|m| m.present) {
            return;
        }
        self.select_scope(Some(i), ScopeDestination::Remembered, w, cx);
        self.switch(Entry::History, w, cx);
        if let Some(row) = self
            .timeline
            .rows
            .iter()
            .position(|&(owner, n)| owner == i && self.members[i].log.rows[n].id == oid)
        {
            self.log_cursor = row;
            self.log_scroll.scroll_to_item(row, ScrollStrategy::Top);
        }
        self.show_commit_detail(i, oid, None, cx);
    }

    fn show_commit_detail(
        &mut self,
        i: usize,
        oid: String,
        base: Option<(usize, String)>,
        cx: &mut Context<Self>,
    ) {
        self.ensure_diff(i, cx);
        self.compare_base = base;
        let diff = &self.diff.as_ref().unwrap().1;
        diff.update(cx, |v, cx| {
            if let Some((_, first)) = &self.compare_base {
                v.set_commits(first, Some(&oid), cx)
            } else {
                v.set_commits(&oid, None, cx)
            }
        });
        self.selected = Some((i, oid));
        cx.notify();
    }

    fn open_range_diff(
        &mut self,
        tree: Worktree,
        entry: &FocusHandle,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(member) = self
            .members
            .iter_mut()
            .find(|member| member.present && member.tree == tree)
        else {
            return;
        };
        let dialog = member.log.range_diff.get_or_insert_with(|| {
            let dialog = cx.new(|cx| RangeDiffView::new(tree.clone(), w, cx));
            cx.subscribe_in(
                &dialog,
                w,
                move |this, _, event: &OpenRangeDiffCommit, _, cx| {
                    let Some(owner) = this
                        .members
                        .iter()
                        .position(|member| member.present && member.tree == tree)
                    else {
                        return;
                    };
                    if let Some((row, _)) = this.commit_row(&tree, &event.0) {
                        this.log_cursor = row;
                        this.log_scroll.scroll_to_item(row, ScrollStrategy::Top);
                    }
                    this.show_commit_detail(owner, event.0.clone(), None, cx);
                },
            )
            .detach();
            dialog
        });
        w.focus(entry, cx);
        RangeDiffView::open(dialog.clone(), w, cx);
    }

    fn range_diff_button(
        &self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = message("range_diff");
        let focus = w
            .use_keyed_state("range-diff-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let button = Button::new("range-diff")
            .ghost()
            .small()
            .icon(IconName::Replace)
            .when(!compact, |button| button.label(label.clone()))
            .accessibility_label(label.clone())
            .tooltip(label)
            .track_focus(&focus);
        if let Some(tree) = self.action_target() {
            return button
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.open_range_diff(tree.clone(), &focus, w, cx);
                }))
                .into_any_element();
        }
        let view = cx.weak_entity();
        button
            .disabled(self.target_count() == 0)
            .on_click(|_, _, _| {})
            .dropdown_menu(move |mut menu, _, cx| {
                let Some(folder) = view.upgrade() else {
                    return menu;
                };
                for (tree, _) in folder.read(cx).targets() {
                    let tree = tree.clone();
                    let view = view.clone();
                    let focus = focus.clone();
                    let path = dunce::simplified(&tree.root_path).display().to_string();
                    menu = menu.item(PopupMenuItem::new(path).on_click(move |_, w, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.open_range_diff(tree.clone(), &focus, w, cx)
                        });
                    }));
                }
                menu
            })
            .into_any_element()
    }

    fn log_rows(&self, range: Range<usize>, compact: bool, cx: &Context<Self>) -> Vec<AnyElement> {
        range
            .filter_map(|k| {
                let &(i, j) = self.timeline.rows.get(k)?;
                let m = &self.members[i];
                let c = &m.log.rows[j];
                let selected = self
                    .selected
                    .as_ref()
                    .is_some_and(|(owner, id)| *owner == i && id == &c.id);
                let refs = m.log.labels.get(&c.id).map(String::as_str).unwrap_or("");
                let title = format!("{} · {} · {} · {}", m.name, c.subject, c.author, c.id);
                let base = self
                    .compare_base
                    .as_ref()
                    .is_some_and(|(owner, id)| *owner == i && id == &c.id);
                let compare_allowed = self.selected.as_ref().is_some_and(|(owner, id)| {
                    self.members[*owner].tree.common_git_dir == m.tree.common_git_dir && *id != c.id
                });
                let relation = format!("{} · {}", message("history_parents"), c.parents.join(", "));
                let height = px(29.);
                let cells = div()
                    .h(height)
                    .w_full()
                    .flex()
                    .gap_2()
                    .items_center()
                    .pr_2()
                    .overflow_hidden()
                    .child(self.timeline.graph.element(k, cx))
                    .child(self.dot(i))
                    .child(div().flex_1().min_w_0().truncate().child(c.subject.clone()))
                    .when(!refs.is_empty(), |d| {
                        d.child(
                            Tag::secondary()
                                .xsmall()
                                .max_w(px(if compact { 65. } else { 120. }))
                                .child(Label::new(refs.to_owned()).min_w_0().truncate()),
                        )
                    })
                    .child(
                        div()
                            .w(px(if compact { 80. } else { 110. }))
                            .truncate()
                            .text_xs()
                            .child(m.name.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(AuthorAvatar::new(c.author.clone(), &c.author_email))
                            .when(!compact, |d| {
                                d.w(px(100.))
                                    .child(div().min_w_0().truncate().child(c.author.clone()))
                            }),
                    )
                    .child(
                        div()
                            .w(px(if compact { 86. } else { 120. }))
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child({
                                let time = timestamp(c.timestamp);
                                if compact {
                                    time.get(5..).unwrap_or(&time).to_owned()
                                } else {
                                    time
                                }
                            }),
                    )
                    .when(!compact, |d| {
                        d.child(
                            div()
                                .w(px(70.))
                                .font_family("monospace")
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(c.id.chars().take(8).collect::<String>()),
                        )
                    })
                    .child(div().w(px(22.)).when(compare_allowed, |d| {
                        d.child(
                            Button::new(("add-to-comparison", k))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Plus)
                                .accessibility_label(format!(
                                    "{} · {}",
                                    message("history_compare"),
                                    c.subject
                                ))
                                .tooltip(message("history_compare"))
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    cx.stop_propagation();
                                    w.focus(&this.log_focus, cx);
                                    this.select_commit(k, true, cx);
                                })),
                        )
                    }));
                let line = ListItem::new(("folder-commit", k))
                    .role(Role::ListBoxOption)
                    .aria_selected(selected || base)
                    .aria_description(relation)
                    .accessibility_label(title.clone())
                    .tooltip(move |w, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(title.clone()).build(w, cx)
                    })
                    .selected(selected)
                    .secondary_selected(base)
                    .h(height)
                    .w_full()
                    .p_0()
                    .text_size(px(13.))
                    .cursor_pointer()
                    .child(cells)
                    .on_click(cx.listener(move |this, e: &ClickEvent, w, cx| {
                        w.focus(&this.log_focus, cx);
                        this.select_commit(k, e.modifiers().shift, cx);
                    }));
                let tree = m.tree.clone();
                let id = c.id.clone();
                let view = cx.entity().downgrade();
                Some(
                    attach(line, move |menu, _, cx| {
                        Self::commit_menu(menu, view.clone(), &tree, &id, cx)
                    })
                    .into_any_element(),
                )
            })
            .collect()
    }

    pub(super) fn history_panel(&self, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.path_search.open {
            return self.path_search_panel(cx);
        }
        let compact = w.viewport_size().width < px(960.);
        let rail = self.show_refs && (!compact || self.mobile_refs);
        let list = uniform_list(
            "folder-commits",
            self.timeline.rows.len(),
            cx.processor(move |this, r: Range<usize>, _, cx| {
                if r.end.saturating_add(12) >= this.timeline.rows.len()
                    && let Some((i, _)) = this.timeline.more
                {
                    this.load_history(i, false, cx);
                }
                this.log_rows(r, compact, cx)
            }),
        )
        .size_full()
        .track_scroll(&self.log_scroll);
        let mut content = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                Toolbar::new("folder-history-toolbar")
                    .aria_label(message("history"))
                    .flex_none()
                    .flex()
                    .gap_2()
                    .items_center()
                    .p_2()
                    .child(
                        Button::new("refs-toggle")
                            .ghost()
                            .small()
                            .icon(IconName::PanelLeft)
                            .accessibility_label(message("folder_show_refs"))
                            .tooltip(message("folder_show_refs"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if compact {
                                    this.mobile_refs = !this.mobile_refs;
                                    this.show_refs = true;
                                } else {
                                    this.show_refs = !this.show_refs;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div().min_w_0().max_w(px(370.)).flex_1().child(
                            Input::new(&self.keyword)
                                .prefix(Icon::new(IconName::Search).small())
                                .cleanable(true)
                                .aria_label(message("folder_find_commit")),
                        ),
                    )
                    .child(self.quick_buttons(compact, cx))
                    .child(self.path_search_button(cx))
                    .child(self.range_diff_button(compact, w, cx))
                    .child(
                        Button::new("graph-position")
                            .small()
                            .ghost()
                            .icon(IconName::PanelBottom)
                            .accessibility_label(message(if self.graph_at_bottom {
                                "session_graph_main"
                            } else {
                                "session_graph_bottom"
                            }))
                            .tooltip(message(if self.graph_at_bottom {
                                "session_graph_main"
                            } else {
                                "session_graph_bottom"
                            }))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.graph_at_bottom = !this.graph_at_bottom;
                                cx.notify();
                            })),
                    )
                    .children(self.commit_actions(compact, cx)),
            )
            .child(Separator::horizontal().h(px(1.)).w_full())
            .when(self.filters.open(), |section| {
                section.child(self.filter_controls(cx))
            })
            .child(
                div()
                    .flex()
                    .h(px(25.))
                    .items_center()
                    .gap_2()
                    .px_2()
                    .bg(cx.theme().muted)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(Label::new(message("folder_graph")).w(px(graph::WIDTH)))
                    .child(Label::new(message("folder_subject")).flex_1().min_w_0())
                    .child(Label::new(message("repositories")).w(px(if compact {
                        80.
                    } else {
                        110.
                    })))
                    .when(!compact, |d| {
                        d.child(Label::new(message("history_author")).w(px(100.)))
                    })
                    .child(Label::new(message("folder_date")).w(px(if compact {
                        86.
                    } else {
                        120.
                    })))
                    .when(!compact, |d| {
                        d.child(Label::new(message("history_hash")).w(px(70.)))
                    })
                    .child(div().w(px(22.))),
            )
            .child(
                div()
                    .id("folder-log-list")
                    .role(Role::ListBox)
                    .aria_label(message("folder_graph"))
                    .track_focus(&self.log_focus)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .vertical_scrollbar(&self.log_scroll)
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, w, cx| {
                        let len = this.timeline.rows.len();
                        if len == 0 {
                            return;
                        }
                        if context_menu::is_trigger(e) {
                            let row = this.log_cursor.min(len - 1);
                            let (owner, n) = this.timeline.rows[row];
                            let member = &this.members[owner];
                            let tree = member.tree.clone();
                            let id = member.log.rows[n].id.clone();
                            let view = cx.entity().downgrade();
                            let anchor = context_menu::list_anchor(&this.log_scroll, row);
                            cx.stop_propagation();
                            context_menu::show(w, cx, anchor, move |menu, _, cx| {
                                Self::commit_menu(menu, view, &tree, &id, cx)
                            });
                            return;
                        }
                        let n = match e.keystroke.key.as_str() {
                            "up" => this.log_cursor.saturating_sub(1),
                            "down" => (this.log_cursor + 1).min(len - 1),
                            "home" => 0,
                            "end" => len - 1,
                            "enter" => {
                                this.select_commit(
                                    this.log_cursor,
                                    e.keystroke.modifiers.shift,
                                    cx,
                                );
                                return;
                            }
                            _ => return,
                        };
                        this.log_cursor = n;
                        this.log_scroll.scroll_to_item(n, ScrollStrategy::Nearest);
                        this.select_commit(n, false, cx);
                        cx.stop_propagation();
                    })),
            );
        let mut loading = self.skipped.is_none();
        let mut errors = Vec::new();
        let mut retry = Vec::new();
        for (i, member) in self
            .members
            .iter()
            .enumerate()
            .filter(|(i, member)| member.present && self.scope.is_none_or(|owner| owner == *i))
        {
            let pending = member.log.request.pending();
            loading |= pending;
            if let Some(error) = &member.log.error {
                errors.push(format!("{} · {error}", member.name));
                if !pending && !member.waiting_for_watch {
                    retry.push(i);
                }
            }
        }
        let failed = !errors.is_empty();
        let empty = self.timeline.rows.is_empty();
        let no_matches = empty && !loading && !failed;
        let notice = if failed {
            Some((Role::Alert, errors.join("\n").into()))
        } else {
            no_matches.then(|| (Role::Status, message("folder_no_history")))
        };
        content = content.child(
            panel_feedback(
                (empty && loading).then(|| message("history_loading")),
                notice,
            )
            .px_3()
            .when(
                no_matches && self.filter == HistoryFilter::default(),
                |bar| {
                    bar.left(
                        Button::new("empty-view-changes")
                            .small()
                            .ghost()
                            .label(message("view_changes"))
                            .on_click(cx.listener(|v, _, w, cx| v.switch(Entry::Changes, w, cx))),
                    )
                },
            )
            .when(failed, |bar| {
                bar.right(
                    Button::new("retry-folder-history")
                        .small()
                        .ghost()
                        .label(message("diff_retry"))
                        .disabled(retry.is_empty())
                        .on_click(cx.listener(move |this, _, w, cx| {
                            w.focus(&this.log_focus, cx);
                            for &i in &retry {
                                this.load_history(i, true, cx);
                            }
                            cx.notify();
                        })),
                )
            })
            .when_some(self.timeline.more, |bar, (i, _)| {
                bar.right(
                    Button::new("load-folder-page")
                        .small()
                        .ghost()
                        .label(message("folder_more"))
                        .disabled(self.members[i].log.request.pending())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.load_history(i, false, cx)),
                        ),
                )
            }),
        );
        let main = match &self.diff {
            Some((owner, d)) if self.expanded => self.notes_detail(*owner, d, w, cx),
            Some((owner, d)) if self.graph_at_bottom => self.split(
                super::layout::Pane::GraphBottom,
                self.notes_detail(*owner, d, w, cx),
                content.into_any_element(),
                w,
                cx,
            ),
            Some((owner, d)) => self.split(
                super::layout::Pane::Graph,
                content.into_any_element(),
                self.notes_detail(*owner, d, w, cx),
                w,
                cx,
            ),
            None if self.graph_at_bottom => self.split(
                super::layout::Pane::GraphBottom,
                div()
                    .flex_1()
                    .p_3()
                    .text_color(cx.theme().muted_foreground)
                    .child(message("diff_pick"))
                    .into_any_element(),
                content.into_any_element(),
                w,
                cx,
            ),
            None => content.into_any_element(),
        };
        if rail {
            self.split(
                super::layout::Pane::References,
                self.refs_panel(cx).flex_1().into_any_element(),
                main,
                w,
                cx,
            )
        } else {
            main
        }
    }

    fn commit_actions(&self, compact: bool, cx: &Context<Self>) -> Option<AnyElement> {
        let (owner, id) = self.selected.as_ref()?;
        if self.compare_base.is_some() || !self.members[*owner].present {
            return None;
        }
        let request = OpenOperations::new(self.members[*owner].tree.clone());
        let id = id.clone();
        let view = cx.entity().downgrade();
        Some(
            Button::new("commit-history-operations")
                .ghost()
                .small()
                .label(if compact {
                    "⋯".into()
                } else {
                    message("git_commit_actions")
                })
                .accessibility_label(message("git_commit_actions"))
                .tooltip(message("git_commit_actions"))
                .on_click(|_, _, _| {})
                .dropdown_menu(move |mut menu, _, _| {
                    for action in COMMIT_ACTIONS {
                        let mut request = request.clone();
                        request.seed = Some((action, id.clone().into()));
                        let view = view.clone();
                        menu = menu.item(PopupMenuItem::new(message(action.key())).on_click(
                            move |_, _, cx| {
                                let _ = view.update(cx, |_, cx| cx.emit(request.clone()));
                            },
                        ));
                    }
                    menu
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Commit, HistoryFilter, HistoryQuery, Member, Timeline, Worktree};
    use crate::git::support::GitFixture;
    use std::sync::{Arc, atomic::Ordering};
    fn source(store: &str, log: &[(&str, i64)], done: bool) -> Member {
        let tree = Worktree {
            root_path: store.into(),
            git_dir: store.into(),
            common_git_dir: store.into(),
        };
        let mut m = Member::new(tree, store.into());
        m.log.rows = log
            .iter()
            .map(|(id, time)| Commit {
                id: id.to_string(),
                timestamp: *time,
                parents: vec![],
                subject: String::new(),
                author: String::new(),
                author_email: String::new(),
            })
            .collect();
        m.log.done = done;
        m
    }
    #[test]
    fn interleaved_logs_keep_repo_identity_and_do_not_skip_a_page_boundary() {
        let mut sources = [
            source("a", &[("same", 100), ("mid", 80)], false),
            source("b", &[("same", 95), ("old", 50)], true),
            source("a", &[("same", 100)], true),
        ];
        sources[0].log.rows[1].parents.push("last".into());
        let mut first = Timeline::build(&sources, None);
        assert_eq!(first.rows, [(0, 0), (1, 0), (0, 1)]);
        assert_eq!(first.more, Some((0, 2)));
        assert!(!first.resume(&sources, 1));
        sources[0].log.rows.push(Commit {
            id: "last".into(),
            timestamp: 70,
            parents: vec![],
            subject: String::new(),
            author: String::new(),
            author_email: String::new(),
        });
        sources[0].log.done = true;
        assert!(first.resume(&sources, 0));
        assert_eq!(first.rows, [(0, 0), (1, 0), (0, 1), (0, 2), (1, 1)]);
        assert_eq!(first.more, None);
        let rebuilt = Timeline::build(&sources, None);
        assert_eq!(first.rows, rebuilt.rows);
        assert_eq!(first.graph, rebuilt.graph);
    }

    #[test]
    fn paging_after_a_duplicate_resumes_at_the_raw_offset() {
        let mut sources = [
            source("shared", &[("same", 100)], true),
            source("shared", &[("same", 100)], false),
            source("other", &[("old", 50)], true),
        ];
        let mut timeline = Timeline::build(&sources, None);
        assert_eq!(timeline.rows, [(0, 0)]);
        assert_eq!(timeline.more, Some((1, 1)));

        sources[1].log.done = true;
        assert!(timeline.resume(&sources, 1));
        assert_eq!(timeline.rows, [(0, 0), (2, 0)]);
        assert_eq!(timeline.more, None);
    }

    #[test]
    fn warm_history_survives_cancelled_paging_but_checks_filters_and_invalidation() {
        let fixture = GitFixture::new();
        let tree = Worktree::discover(&fixture.repo).unwrap();
        let filter = HistoryFilter::default();
        let mut member = Member::new(tree, "repo".into());
        let paging = member.log.request.start();
        let query = HistoryQuery::resolve(&member.tree, filter.clone(), 0, &paging).unwrap();
        member.log.query = Some(Arc::new(query));
        member.log.cancel();
        assert!(paging.load(Ordering::Acquire));
        assert!(member.log.is_current(&filter));

        let typed = HistoryFilter {
            keyword: "another".into(),
            ..filter.clone()
        };
        assert!(!member.log.is_current(&typed));
        member.log.invalidate_snapshot();
        assert!(!member.log.is_current(&filter));
    }
}
