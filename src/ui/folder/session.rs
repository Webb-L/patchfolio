use super::*;
use crate::storage::{SessionEntry, SessionFilter, SessionLayout, SessionProject};
use std::collections::BTreeMap;

impl Workspace {
    pub(in crate::ui) fn restore_project(
        &mut self,
        project: SessionProject,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.block_folder_replacement(w, cx) {
            return;
        }
        if self.guard_folder_navigation(w, cx, {
            let project = project.clone();
            move |this, w, cx| this.restore_project(project, w, cx)
        }) {
            return;
        }
        let root = PathBuf::from(&project.path);
        if !root.is_dir()
            && (project.recursive
                || !project
                    .pinned_worktrees
                    .iter()
                    .any(|path| Path::new(path).is_dir()))
        {
            self.missing_project = Some(root);
            cx.notify();
            return;
        }
        self.missing_project = None;
        self.failure = None;
        let view = self.install_view(root.clone(), project.recursive, w, cx);
        view.update(cx, |view, cx| view.restore(project, w, cx));
        self.show_workspace(w, cx);
    }
}

impl FolderView {
    pub(super) fn session_entry(&self) -> SessionEntry {
        if self.dashboard {
            SessionEntry::Dashboard
        } else {
            match self.entry {
                Entry::Files => self.files_resume,
                Entry::Changes => SessionEntry::Changes,
                Entry::History => SessionEntry::History,
            }
        }
    }

    pub(in crate::ui) fn session_snapshot(&self) -> (SessionProject, SessionLayout) {
        let layout = self.panes.session_layout(self.graph_at_bottom);
        if let Some(project) = &self.restoring {
            return (project.clone(), layout);
        }
        let mut filters = self.restored_filters.clone();
        for (scope, state) in &self.saved_scopes {
            filters.insert(self.scope_path(*scope), state.filter.clone());
        }
        filters.insert(self.scope_path(self.scope), self.filter.clone());
        (
            SessionProject {
                path: self.root.as_os_str().to_owned(),
                recursive: self.recursive,
                pinned_worktrees: self
                    .pinned
                    .iter()
                    .map(|p| p.as_os_str().to_owned())
                    .collect(),
                active_worktree: self.scope_path(self.scope).or_else(|| {
                    self.missing_worktree
                        .as_ref()
                        .map(|path| path.as_os_str().to_owned())
                }),
                entry: self.session_entry(),
                filters: filters
                    .into_iter()
                    .filter(|(_, filter)| *filter != HistoryFilter::default())
                    .map(|(worktree, filter)| SessionFilter { worktree, filter })
                    .collect(),
            },
            layout,
        )
    }

    pub(super) fn scope_path(&self, scope: Option<usize>) -> Option<OsString> {
        scope.map(|i| self.members[i].tree.root_path.as_os_str().to_owned())
    }

    fn restore(&mut self, project: SessionProject, w: &mut Window, cx: &mut Context<Self>) {
        self.pinned = project.pinned_worktrees.iter().map(PathBuf::from).collect();
        if !self.recursive && self.pinned.is_empty() {
            self.pinned.push(self.root.clone());
        }
        self.restored_filters = project
            .filters
            .iter()
            .map(|item| (item.worktree.clone(), item.filter.clone()))
            .collect::<BTreeMap<_, _>>();
        self.filter = self
            .restored_filters
            .get(&None)
            .cloned()
            .unwrap_or_default();
        self.keyword.update(cx, |input, cx| {
            input.set_value(self.filter.keyword.clone(), w, cx);
        });
        self.restoring = Some(project);
        self.rescan(false, w, cx);
    }

    pub(super) fn restore_scope(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.restoring.take() else {
            return;
        };
        let active = project.active_worktree.map(PathBuf::from);
        let scope = active.as_ref().and_then(|path| {
            self.members
                .iter()
                .position(|member| member.present && member.tree.root_path == *path)
        });
        self.missing_worktree = active.filter(|_| scope.is_none());
        self.dashboard = project.entry == SessionEntry::Dashboard;
        self.entry = if project.entry == SessionEntry::Changes {
            Entry::Changes
        } else {
            Entry::History
        };
        let panes = self.panes;
        self.select_scope(scope, ScopeDestination::Remembered, w, cx);
        self.panes = panes;
        if self.dashboard {
            // Watch registration can finish before a single-repository session restores its page.
            self.show_dashboard(cx);
        } else if self.entry == Entry::History {
            self.ensure_history(cx);
        }
        if let Some(i) = scope {
            let tree = self.members[i].tree.clone();
            let task = cx.background_executor().spawn(async move {
                let recovering = tree.operation().is_ok_and(|state| state.is_some());
                (tree, recovering)
            });
            cx.spawn(async move |view, cx| {
                let (tree, recovering) = task.await;
                if recovering {
                    let _ = view.update(cx, |view, cx| {
                        if view.scope == Some(i) {
                            cx.emit(OpenOperations::new(tree));
                        }
                    });
                }
            })
            .detach();
        }
    }

    pub(super) fn missing_worktree(&self, cx: &Context<Self>) -> Option<StatusBar> {
        let path = self.missing_worktree.clone()?;
        let forget = path.clone();
        let status = t!("session_missing_worktree", path = path.display()).into_owned();
        Some(
            notice_summary(status.into())
                .right(
                    Button::new("restore-missing-worktree")
                        .small()
                        .label(message("session_reopen"))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            let (mut project, _) = this.session_snapshot();
                            project.active_worktree = Some(path.as_os_str().to_owned());
                            this.restore(project, w, cx);
                        })),
                )
                .right(
                    Button::new("forget-missing-worktree")
                        .small()
                        .label(message("session_remove"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.missing_worktree = None;
                            this.pinned.retain(|path| *path != forget);
                            this.restored_filters
                                .remove(&Some(forget.as_os_str().to_owned()));
                            cx.notify();
                        })),
                ),
        )
    }
}
