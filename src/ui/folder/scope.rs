use super::*;
use gpui_kit::component::{
    label::Label,
    menu::{DropdownMenu, PopupMenuItem},
};

#[derive(Clone, Copy)]
pub(super) enum ScopeDestination {
    Remembered,
    Initial(Entry),
    ChangesSummary,
}

pub(super) struct ScopeState {
    entry: Entry,
    logs: Vec<(usize, super::history::RepoLog)>,
    panes: super::layout::PaneSizes,
    pub(super) filter: HistoryFilter,
    file: Option<(usize, PathBuf, Side)>,
    diff: Option<(usize, Entity<DiffView>)>,
    diff_dirty: bool,
    expanded: bool,
    selected: Option<(usize, String)>,
    base: Option<(usize, String)>,
    tree_scroll: UniformListScrollHandle,
    log_scroll: UniformListScrollHandle,
    tree_position: Option<(usize, PathBuf)>,
    log_cursor: usize,
}

impl FolderView {
    pub(in crate::ui) fn location(&self) -> RecentFolder {
        if let Some(i) = self.scope {
            RecentFolder::Repository(self.members[i].tree.root_path.clone().into_os_string())
        } else if self.recursive {
            RecentFolder::Workspace(self.root.clone().into_os_string())
        } else {
            RecentFolder::Repository(self.root.clone().into_os_string())
        }
    }

    pub(in crate::ui) fn targets(&self) -> impl Iterator<Item = (&Worktree, &str)> {
        self.members
            .iter()
            .filter(|m| m.present)
            .map(|m| (&m.tree, m.name.as_str()))
    }
    pub(in crate::ui) fn target_count(&self) -> usize {
        self.targets().count()
    }
    pub(in crate::ui) fn action_target(&self) -> Option<Worktree> {
        let selected = match self.entry {
            Entry::Files => None,
            Entry::History => self.diff.as_ref().map(|(i, _)| *i),
            Entry::Changes => self.file.as_ref().map(|(i, _, _)| *i),
        };
        let owner = if self.dashboard {
            None
        } else {
            self.scope.or(selected)
        };
        owner
            .and_then(|i| self.members.get(i))
            .filter(|m| m.present)
            .map(|m| m.tree.clone())
            .or_else(|| {
                (self.target_count() == 1).then(|| self.targets().next().unwrap().0.clone())
            })
    }

    pub(in crate::ui) fn organization_request(&self, tree: Worktree) -> OpenOrganization {
        let mut paths = BTreeSet::new();
        if self.entry == Entry::Changes
            && !self.dashboard
            && let Some((index, member)) = self
                .members
                .iter()
                .enumerate()
                .find(|(_, member)| member.present && member.tree == tree)
        {
            paths = member.selected_files.clone();
            if paths.is_empty()
                && let Some((_, path, _)) =
                    self.file.as_ref().filter(|(owner, _, _)| *owner == index)
            {
                paths.insert(path.clone());
            }
        }
        OpenOrganization { tree, paths }
    }

    pub(in crate::ui) fn scope_button(
        &self,
        compact: bool,
        owner: &Entity<Self>,
        _: &Context<Workspace>,
    ) -> impl IntoElement {
        let label = self
            .scope
            .map(|i| self.members[i].name.clone())
            .unwrap_or_else(|| message("all_worktrees").to_string());
        let owner = owner.downgrade();
        let focus = self.scope_focus.clone();
        Button::new("worktree-scope")
            .ghost()
            .icon(assets::IconName::GitBranch)
            .when(!compact, |b| b.label(label.clone()).max_w(px(180.)))
            .accessibility_label(format!("{} · {label}", message("worktree")))
            .tooltip(label)
            .track_focus(&focus)
            .on_click(|_, _, _| {})
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, w, cx| {
                let Some(entity) = owner.upgrade() else {
                    return menu;
                };
                let view = entity.read(cx);
                let viewport = w.viewport_size();
                let width = (viewport.width - px(32.)).min(px(420.));
                let all = owner.clone();
                menu = menu.label(message("worktree")).item(
                    PopupMenuItem::new(message("all_worktrees"))
                        .checked(view.scope.is_none())
                        .on_click(move |_, w, cx| {
                            let _ = all.update(cx, |v, cx| {
                                v.select_scope(None, ScopeDestination::Remembered, w, cx)
                            });
                        }),
                );
                for (i, m) in view.members.iter().enumerate().filter(|(_, m)| m.present) {
                    let owner = owner.clone();
                    let path = dunce::simplified(&m.tree.root_path);
                    let label = match path.strip_prefix(dunce::simplified(&view.root)) {
                        Ok(_) => m.name.clone(),
                        Err(_) => path.display().to_string(),
                    };
                    let full_path = path.display().to_string();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            let full_path = full_path.clone();
                            div()
                                .id(("scope-path", i))
                                .w(width - px(48.))
                                .min_h(px(26.))
                                .line_height(px(26.))
                                .child(Label::new(label.clone()).truncate())
                                .tooltip(move |w, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(full_path.clone())
                                        .build(w, cx)
                                })
                        })
                        .checked(view.scope == Some(i))
                        .on_click(move |_, w, cx| {
                            let _ = owner.update(cx, |v, cx| {
                                v.select_scope(Some(i), ScopeDestination::Remembered, w, cx)
                            });
                        }),
                    );
                }
                menu.max_w(width)
                    .max_h((viewport.height * 0.55).min(px(330.)))
                    .scrollable(true)
            })
            .on_open_change(move |open, w, cx| {
                if !*open {
                    focus.focus(w, cx);
                }
            })
    }

    pub(super) fn select_scope(
        &mut self,
        scope: Option<usize>,
        destination: ScopeDestination,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scope != scope
            && self.guard_files(w, cx, move |this, w, cx| {
                this.select_scope(scope, destination, w, cx);
            })
        {
            return;
        }
        self.apply_scope(scope, destination, w, cx);
    }

    fn apply_scope(
        &mut self,
        scope: Option<usize>,
        destination: ScopeDestination,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if scope.is_some_and(|i| !self.members.get(i).is_some_and(|m| m.present)) {
            return;
        }
        let scope_changed = self.scope != scope;
        let stay_in_files = matches!(destination, ScopeDestination::Initial(Entry::Files))
            || (matches!(destination, ScopeDestination::Remembered)
                && !self.dashboard
                && self.entry == Entry::Files);
        if scope_changed {
            self.close_path_search();
            let logs = self
                .members
                .iter_mut()
                .enumerate()
                .filter(|(i, m)| m.present && self.scope.is_none_or(|scope| scope == *i))
                .map(|(i, m)| {
                    let mut log = std::mem::take(&mut m.log);
                    log.cancel();
                    (i, log)
                })
                .collect();
            self.saved_scopes.insert(
                self.scope,
                ScopeState {
                    entry: if self.entry == Entry::Files {
                        match self.files_resume {
                            SessionEntry::History => Entry::History,
                            _ => Entry::Changes,
                        }
                    } else {
                        self.entry
                    },
                    logs,
                    panes: self.panes,
                    filter: std::mem::take(&mut self.filter),
                    file: self.file.take(),
                    diff: self.diff.take(),
                    diff_dirty: false,
                    expanded: self.expanded,
                    selected: self.selected.take(),
                    base: self.compare_base.take(),
                    tree_scroll: self.tree_scroll.clone(),
                    log_scroll: self.log_scroll.clone(),
                    tree_position: self.tree_position(),
                    log_cursor: self.log_cursor,
                },
            );
            self.scope = scope;
            let state = self.saved_scopes.remove(&scope);
            self.entry = state
                .as_ref()
                .map(|s| s.entry)
                .or(match destination {
                    ScopeDestination::Initial(entry) => Some(entry),
                    _ => None,
                })
                .unwrap_or(self.entry);
            self.expanded = false;
            let mut tree_position = None;
            if let Some(s) = state {
                self.panes = s.panes;
                for (i, mut log) in s.logs {
                    let member = &mut self.members[i];
                    if member.present {
                        if self.membership.is_none() || member.monitor_error.is_some() {
                            log.invalidate_snapshot();
                        }
                        member.log = log;
                    }
                }
                self.filter = s.filter;
                self.file = s.file;
                self.selected = s.selected;
                self.compare_base = s.base;
                self.diff = s.diff;
                self.expanded = s.expanded;
                if s.diff_dirty
                    && let Some((_, diff)) = &self.diff
                {
                    diff.update(cx, |v, cx| v.refresh(cx));
                }
                self.tree_scroll = s.tree_scroll;
                self.log_scroll = s.log_scroll;
                tree_position = s.tree_position;
                self.log_cursor = s.log_cursor;
            } else {
                self.filter = self
                    .restored_filters
                    .get(&self.scope_path(scope))
                    .cloned()
                    .unwrap_or_default();
                self.tree_scroll = UniformListScrollHandle::new();
                self.log_scroll = UniformListScrollHandle::new();
                self.log_cursor = 0;
            }
            self.search_revision += 1;
            self.keyword.update(cx, |input, cx| {
                input.set_value(self.filter.keyword.clone(), w, cx)
            });
            self.ref_search
                .update(cx, |input, cx| input.set_value("", w, cx));
            self.filters.close();
            self.rebuild_log();
            self.rebuild_tree();
            self.restore_tree_position(tree_position);
            self.rebuild_refs(cx);
        }
        if stay_in_files {
            self.entry = Entry::Files;
            self.dashboard = false;
        }
        if matches!(destination, ScopeDestination::ChangesSummary) {
            self.dashboard = false;
            self.entry = Entry::Changes;
            self.file = None;
        }
        if self.dashboard || self.entry != Entry::History {
            self.stop_history_paging(None);
        }
        if scope_changed && !self.dashboard && self.entry == Entry::History {
            self.ensure_history(cx);
        }
        self.prepare_scope(w, cx);
        cx.notify();
    }

    pub(super) fn invalidate_saved_scopes(&mut self, i: usize, shared: bool) {
        for state in self.saved_scopes.values_mut() {
            if state.diff.as_ref().is_some_and(|(owner, _)| *owner == i) {
                state.diff_dirty = true;
            }
            if shared && let Some((_, log)) = state.logs.iter_mut().find(|(owner, _)| *owner == i) {
                log.invalidate_snapshot();
            }
        }
    }

    pub(super) fn prune_scopes(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let missing = |i: usize| !self.members[i].present;
        self.commit_owner = self.commit_owner.filter(|&i| !missing(i));
        self.saved_scopes.retain(|scope, state| {
            if scope.is_some_and(missing) {
                return false;
            }
            state.logs.retain(|(i, _)| !missing(*i));
            if state.file.as_ref().is_some_and(|(i, _, _)| missing(*i)) {
                state.file = None;
            }
            if state.diff.as_ref().is_some_and(|(i, _)| missing(*i))
                || state.base.as_ref().is_some_and(|(i, _)| missing(*i))
                || state.selected.as_ref().is_some_and(|(i, _)| missing(*i))
            {
                state.diff = None;
                state.base = None;
                state.selected = None;
                state.expanded = false;
                state.diff_dirty = false;
            }
            true
        });
        if self.scope.is_some_and(missing) {
            let removed = self.scope;
            self.invalidate_files(cx);
            self.apply_scope(None, ScopeDestination::Remembered, w, cx);
            self.saved_scopes.remove(&removed);
        } else {
            if self.file.as_ref().is_some_and(|(i, _, _)| missing(*i)) {
                self.file = None;
            }
            if self.diff.as_ref().is_some_and(|(i, _)| missing(*i))
                || self.compare_base.as_ref().is_some_and(|(i, _)| missing(*i))
                || self.selected.as_ref().is_some_and(|(i, _)| missing(*i))
            {
                self.dismiss_diff();
            }
        }
    }

    pub(super) fn prepare_scope(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.entry != Entry::Files {
            self.files.stop_expansion();
            self.files.clear_inline_blame(cx);
        }
        if self.dashboard || self.entry == Entry::Files {
            return;
        }
        if self.entry == Entry::History {
            if let Some(i) = self.scope {
                self.ensure_diff(i, cx);
            }
            return;
        }
        if let Some((i, path, side)) = self.file.take() {
            self.show_file(i, &path, side, w, cx);
        }
        if let Some(i) = self.changes_detail_owner().filter(|_| self.file.is_none()) {
            self.show_commit_summary(i, w, cx);
        }
    }
}
