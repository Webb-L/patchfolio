//! A selected directory owns its worktrees; all selections retain the worktree that supplied them.
mod batch;
mod changes;
mod dashboard;
mod files;
mod filters;
mod history;
mod layout;
mod path_search;
mod references;
mod scope;
mod session;

use super::{
    Failure, Page, RepositoryDestination, Workspace, changes::ChangesView,
    conflicts::OpenOperations, diff::DiffView, dismissible_notice, history::graph::Graph, message,
    notice_summary, organization::OpenOrganization, panel_feedback, workspace::Entry,
};
use crate::git::{
    changes::{ChangeList, Changes, Side},
    dashboard::ChangeCounts,
    discovery::search,
    history::HistoryFilter,
    repository::{RefreshBatch, RefreshQueue, Worktree},
};
use crate::storage::{RecentFolder, SessionEntry, SessionProject};
pub(super) use batch::BatchActivity;
use changes::TreeRow;
use gpui_kit::{
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        input::{InputEvent, InputState},
        label::Label,
        status_bar::StatusBar,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use history::{RepoLog, Timeline};
use rust_i18n::t;
use scope::ScopeDestination;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const REPOSITORY_COLORS: [u32; 18] = [
    0x35a783, 0x8e73c3, 0xc2914e, 0x689fd0, 0xc07587, 0x71a859, 0xd4513c, 0x1d6fad, 0x967616,
    0xa74896, 0x257453, 0x76664f, 0xe18b30, 0x197e85, 0x6d4fad, 0x9b374c, 0x608924, 0x5371bd,
];
const FILE_TREE_ROW_HEIGHT: Pixels = px(28.);

#[derive(Default)]
struct RepositoryColors {
    by_git_dir: HashMap<PathBuf, u32>,
    next_candidate: u32,
}

impl RepositoryColors {
    fn remember(&mut self, git_dir: &Path) {
        let preset = REPOSITORY_COLORS.get(self.by_git_dir.len()).copied();
        self.by_git_dir
            .entry(git_dir.to_owned())
            .or_insert_with(|| {
                if let Some(color) = preset {
                    return color;
                }
                // The odd multiplier visits each 24-bit RGB value once.
                let (step, color) = (self.next_candidate..=0xff_ffff)
                    .map(|step| (step, step.wrapping_mul(0x5bd1e995) & 0xff_ffff))
                    .find(|&(_, color)| {
                        let [_, r, g, b] = color.to_be_bytes().map(u32::from);
                        let brightness = (3 * r + 6 * g + b) / 10;
                        (68..=178).contains(&brightness)
                            && r.max(g).max(b) - r.min(g).min(b) >= 55
                            && !REPOSITORY_COLORS.contains(&color)
                    })
                    .expect("repository colors exhausted");
                self.next_candidate = step + 1;
                color
            });
    }
}

struct Member {
    tree: Worktree,
    name: String,
    present: bool,
    changes: Option<Arc<ChangeList>>,
    counts: Option<ChangeCounts>,
    outline: Arc<changes::Node>,
    waiting_for_watch: bool,
    reading: Option<bool>,
    pending: bool,
    writing: bool,
    applying: bool,
    selected_files: BTreeSet<PathBuf>,
    error: Option<String>,
    monitor_error: Option<String>,
    detail: Option<Entity<ChangesView>>,
    log: RepoLog,
}

impl Member {
    fn new(tree: Worktree, name: String) -> Self {
        Self {
            tree,
            name,
            present: true,
            changes: None,
            counts: None,
            outline: Default::default(),
            waiting_for_watch: false,

            reading: None,
            pending: false,
            writing: false,
            applying: false,
            selected_files: BTreeSet::new(),
            error: None,
            monitor_error: None,

            detail: None,
            log: RepoLog::default(),
        }
    }
}

pub(super) struct FolderView {
    root: PathBuf,
    recursive: bool,
    pinned: Vec<PathBuf>,
    scope: Option<usize>,
    scope_focus: FocusHandle,
    panes: layout::PaneSizes,
    graph_at_bottom: bool,
    restoring: Option<SessionProject>,
    restored_filters: BTreeMap<Option<OsString>, HistoryFilter>,
    missing_worktree: Option<PathBuf>,
    saved_scopes: HashMap<Option<usize>, scope::ScopeState>,
    pub(super) entry: Entry,
    pub(super) dashboard: bool,
    files: files::FilesPage,
    files_resume: SessionEntry,
    overview: dashboard::Dashboard,
    batch: batch::Batch,
    batch_activity: Entity<BatchActivity>,
    queue: RefreshQueue,
    membership: Option<crate::git::repository::folder_watch::Membership>,
    members: Vec<Member>,
    repository_colors: RepositoryColors,
    scan: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    skipped: Option<usize>,
    collapsed: HashSet<(usize, PathBuf)>,
    tree_rows: Vec<TreeRow>,
    change_total: usize,
    preparing_discard: bool,
    file: Option<(usize, PathBuf, Side)>,
    commit_owner: Option<usize>,
    tree_scroll: UniformListScrollHandle,
    tree_focus: FocusHandle,
    tree_cursor: usize,
    timeline: Timeline,
    keyword: Entity<InputState>,
    ref_search: Entity<InputState>,
    ref_scroll: UniformListScrollHandle,
    path_search: path_search::PathSearch,
    filter: HistoryFilter,
    ref_groups_open_by_default: [bool; references::CATEGORIES.len()],
    toggled_ref_groups: HashSet<String>,
    ref_rows: Vec<references::RefRow>,
    filters: filters::QuickFilters,
    search_revision: u64,
    diff: Option<(usize, Entity<DiffView>)>,
    selected: Option<(usize, String)>,
    expanded: bool,
    log_scroll: UniformListScrollHandle,
    show_refs: bool,
    mobile_refs: bool,
    compare_base: Option<(usize, String)>,
    log_cursor: usize,
    log_focus: FocusHandle,
    notice: Option<String>,
}

struct OpenProject;

impl EventEmitter<OpenProject> for FolderView {}
impl EventEmitter<OpenOperations> for FolderView {}
impl EventEmitter<OpenOrganization> for FolderView {}

impl Drop for FolderView {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.scan.store(true, Ordering::Release);
    }
}

impl Workspace {
    fn show_workspace(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.workspace_open = true;
        self.missing_project = None;
        self.show(Page::Workspace, w, cx);
        self.queue_session_save(cx);
    }

    fn block_folder_replacement(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(folder) = self
            .folder
            .as_ref()
            .filter(|f| f.read(cx).has_pending_writes(cx))
        else {
            return false;
        };
        folder.update(cx, |v, cx| {
            v.notice = Some(message("folder_write_pending").to_string());
            cx.notify();
        });
        self.show_workspace(w, cx);
        true
    }

    pub(super) fn search_folder(&mut self, root: PathBuf, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.failure = None;
        let resolved = root.canonicalize().and_then(|path| {
            if path.metadata()?.is_dir() {
                Ok(path)
            } else {
                Err(std::io::ErrorKind::NotADirectory.into())
            }
        });
        let root = match resolved {
            Ok(path) => path,
            Err(error) => {
                self.failure = Some(Failure::Open(root, error.into()));
                cx.notify();
                return;
            }
        };
        if self.folder.as_ref().is_some_and(|folder| {
            let folder = folder.read(cx);
            folder.root() != root || folder.scope.is_some()
        }) && self.guard_folder_navigation(w, cx, {
            let root = root.clone();
            move |this, w, cx| this.search_folder(root, w, cx)
        }) {
            return;
        }
        if self
            .folder
            .as_ref()
            .is_some_and(|f| f.read(cx).root() != root)
            && self.block_folder_replacement(w, cx)
        {
            return;
        }
        self.remember_folder(RecentFolder::Workspace(root.clone().into_os_string()), cx);
        if let Some(folder) = &self.folder
            && folder.read(cx).root() == root
        {
            folder.update(cx, |v, cx| {
                v.select_scope(None, ScopeDestination::Remembered, w, cx);
                v.show_dashboard(cx);
                if !v.recursive {
                    v.recursive = true;
                    v.rescan(false, w, cx);
                }
            });
        } else {
            self.install_view(root, true, w, cx);
        }
        self.show_workspace(w, cx);
    }

    fn install_view(
        &mut self,
        root: PathBuf,
        recursive: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<FolderView> {
        self.save_session(cx);
        let folder = cx.new(|cx| {
            FolderView::new(
                root,
                recursive,
                self.refresh.clone(),
                self.batch_activity.clone(),
                w,
                cx,
            )
        });
        let layout = self.settings.read(cx).session.layout;
        folder.update(cx, |view, _| {
            view.panes = layout::PaneSizes::from_session(layout);
            view.graph_at_bottom = layout.graph_at_bottom;
        });
        cx.observe(&folder, |this, _, cx| {
            this.queue_session_save(cx);
            cx.notify();
        })
        .detach();
        cx.subscribe_in(&folder, w, |this, _, &OpenProject, w, cx| {
            this.choose(true, w, cx)
        })
        .detach();
        cx.subscribe_in(&folder, w, |this, _, request: &OpenOperations, w, cx| {
            this.open_operations(request, w, cx);
        })
        .detach();
        cx.subscribe_in(&folder, w, |this, _, request: &OpenOrganization, w, cx| {
            this.open_organization(request, w, cx);
        })
        .detach();
        self.folder = Some(folder.clone());
        folder
    }

    pub(super) fn open_in_workspace(
        &mut self,
        tree: Worktree,
        entry: Entry,
        destination: RepositoryDestination,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let recent = RecentFolder::Repository(tree.root_path.clone().into_os_string());
        let reusable = self.folder.as_ref().filter(|folder| {
            (self.workspace_open && destination == RepositoryDestination::Add)
                || folder.read(cx).root() == tree.root_path
        });
        let view = if let Some(folder) = reusable {
            folder.clone()
        } else {
            if self.block_folder_replacement(w, cx) {
                return false;
            }
            self.install_view(tree.root_path.clone(), false, w, cx)
        };
        self.remember_folder(recent, cx);
        view.update(cx, |v, cx| {
            let root = tree.root_path.clone();
            if !v.pinned.contains(&root) {
                v.pinned.push(root);
            }
            let i = v
                .members
                .iter()
                .position(|m| m.present && m.tree == tree)
                .unwrap_or_else(|| v.add_tree(tree, false, true, cx));
            v.dashboard = false;
            v.select_scope(Some(i), ScopeDestination::Initial(entry), w, cx);
            v.rescan(false, w, cx);
        });
        self.show_workspace(w, cx);
        true
    }
}

impl FolderView {
    fn new(
        root: PathBuf,
        recursive: bool,
        queue: RefreshQueue,
        batch_activity: Entity<BatchActivity>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let keyword =
            cx.new(|cx| InputState::new(w, cx).placeholder(message("folder_find_commit")));
        let ref_search =
            cx.new(|cx| InputState::new(w, cx).placeholder(message("folder_find_ref")));
        cx.subscribe(&keyword, |this, field, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && this.filter.keyword != field.read(cx).value().as_str()
            {
                this.filter.keyword = field.read(cx).value().to_string();
                this.search_revision += 1;
                let revision = this.search_revision;
                cx.spawn(async move |view, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                    let _ = view.update(cx, |this, cx| {
                        if revision == this.search_revision {
                            this.reset_history(cx);
                        }
                    });
                })
                .detach();
            }
        })
        .detach();
        cx.subscribe(&ref_search, |this, _, _: &InputEvent, cx| {
            this.rebuild_refs(cx);
            cx.notify();
        })
        .detach();
        let (membership, monitor_failure) =
            match crate::git::repository::folder_watch::start(queue.clone()) {
                Ok((send, events)) => {
                    cx.spawn(async move |view, cx| {
                        while let Ok((owner, problem)) = events.recv().await {
                            if view
                                .update(cx, |this, cx| {
                                    if let Some(i) = this
                                        .members
                                        .iter()
                                        .position(|m| m.present && m.tree == owner)
                                    {
                                        let first =
                                            std::mem::take(&mut this.members[i].waiting_for_watch);
                                        let ready = problem.is_none();
                                        this.members[i].monitor_error = problem;
                                        if first || ready {
                                            // Reconcile the initial list and any open preview after
                                            // registration to catch changes made before coverage.
                                            this.queue.refresh_worktree(&owner);
                                            this.invalidate_log(i, cx);
                                            this.refresh_dashboard_repo(
                                                this.members[i].tree.common_git_dir.clone(),
                                                cx,
                                            );
                                        }
                                        cx.notify();
                                    }
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                        let _ = view.update(cx, |this, cx| {
                            this.membership = None;
                            for i in 0..this.members.len() {
                                if std::mem::take(&mut this.members[i].waiting_for_watch)
                                    && this.members[i].present
                                {
                                    this.queue.refresh_worktree(&this.members[i].tree);
                                    this.invalidate_log(i, cx);
                                    this.refresh_dashboard_repo(
                                        this.members[i].tree.common_git_dir.clone(),
                                        cx,
                                    );
                                }
                            }
                        });
                    })
                    .detach();
                    (Some(send), None)
                }
                Err(e) => (None, Some(e.to_string())),
            };
        let mut this = Self {
            root,
            recursive,
            pinned: vec![],
            scope: None,
            scope_focus: cx.focus_handle(),
            saved_scopes: HashMap::new(),
            panes: Default::default(),
            graph_at_bottom: false,
            restoring: None,
            restored_filters: BTreeMap::new(),
            missing_worktree: None,
            queue,
            entry: Entry::Changes,
            dashboard: recursive,
            files: files::FilesPage::default(),
            files_resume: if recursive {
                SessionEntry::Dashboard
            } else {
                SessionEntry::Changes
            },
            overview: dashboard::Dashboard::new(w, cx),
            batch: batch::Batch::new(w, cx),
            batch_activity,
            members: vec![],
            repository_colors: RepositoryColors::default(),
            membership,
            scan: Arc::default(),
            stop: Arc::default(),
            skipped: None,
            tree_rows: vec![],
            collapsed: HashSet::new(),
            change_total: 0,
            preparing_discard: false,
            file: None,
            commit_owner: None,
            tree_scroll: UniformListScrollHandle::new(),
            tree_cursor: 0,
            tree_focus: cx.focus_handle().tab_stop(true),
            timeline: Timeline::default(),
            keyword,
            ref_search,
            ref_scroll: UniformListScrollHandle::new(),
            path_search: path_search::PathSearch::new(w, cx),
            filter: HistoryFilter::default(),
            ref_groups_open_by_default: [true; references::CATEGORIES.len()],
            toggled_ref_groups: HashSet::new(),
            ref_rows: vec![],
            filters: filters::QuickFilters::new(w, cx),
            search_revision: 0,
            diff: None,
            selected: None,
            expanded: false,
            log_scroll: UniformListScrollHandle::new(),
            show_refs: true,
            mobile_refs: false,
            compare_base: None,
            log_cursor: 0,
            log_focus: cx.focus_handle().tab_stop(true),
            notice: monitor_failure,
        };
        if recursive {
            this.rescan(false, w, cx);
        }
        this
    }
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn name(&self) -> String {
        self.root
            .file_name()
            .unwrap_or(self.root.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
    pub(super) fn switch(&mut self, entry: Entry, w: &mut Window, cx: &mut Context<Self>) {
        if !self.dashboard && self.entry == entry {
            return;
        }
        if entry == Entry::Files && (self.dashboard || self.entry != Entry::Files) {
            self.files_resume = self.session_entry();
        }
        self.dashboard = false;
        if entry != Entry::History {
            self.close_path_search();
            self.stop_history_paging(None);
        }
        self.entry = entry;
        self.prepare_scope(w, cx);
        if entry == Entry::Files {
            self.refresh_files(w, cx);
        }
        if entry == Entry::History {
            self.ensure_history(cx);
        }
        cx.notify();
    }

    pub(in crate::ui) fn open_files_target(
        &mut self,
        root: &Path,
        path: Option<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = self
            .members
            .iter()
            .position(|member| member.present && member.tree.root_path == root);
        if scope.is_none() && root != self.root {
            self.notice = Some(message("menu_stale").to_string());
            cx.notify();
            return;
        }
        if self.scope != scope
            && self.guard_files(w, cx, {
                let root = root.to_owned();
                let path = path.clone();
                move |this, w, cx| this.open_files_target(&root, path, w, cx)
            })
        {
            return;
        }
        self.switch(Entry::Files, w, cx);
        self.select_scope(scope, ScopeDestination::Initial(Entry::Files), w, cx);
        if let Some(path) = path {
            self.open_file_path(path, w, cx);
        }
    }

    pub(super) fn scoped_file_search(
        &mut self,
        contents: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch(Entry::Files, w, cx);
        self.start_file_search(contents, w, cx);
    }

    pub(super) fn refresh_workspace(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.rescan(true, w, cx);
        if !self.dashboard && self.entry == Entry::Files {
            self.refresh_files(w, cx);
        }
    }
    pub(super) fn rescan(
        &mut self,
        refresh_existing: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scan.store(true, Ordering::Release);
        self.scan = Arc::default();
        self.skipped = None;
        self.notice = None;
        let root = self.root.clone();
        let flag = self.scan.clone();
        let (send, receive) = async_channel::bounded(32);
        let recursive = self.recursive;
        let pinned = self.pinned.clone();
        let scan = cx.background_executor().spawn(async move {
            let mut found = HashSet::new();
            let mut publish = |tree: Worktree| {
                if found.insert(tree.git_dir.clone()) {
                    let _ = send.send_blocking(tree);
                }
            };
            let mut skipped = 0;
            let mut shared = HashSet::new();
            let mut repositories = Vec::new();
            let mut record = |tree: Worktree| {
                if shared.insert(tree.common_git_dir.clone()) {
                    repositories.push(tree.clone());
                }
                publish(tree);
            };
            for path in pinned {
                if flag.load(Ordering::Acquire) {
                    return skipped;
                }
                match Worktree::discover(&path) {
                    Ok(tree) => record(tree),
                    Err(crate::git::GitError::Io(e))
                        if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => skipped += 1,
                }
            }
            if recursive {
                skipped += search(&root, &flag, record);
            }
            for tree in repositories {
                if flag.load(Ordering::Acquire) {
                    break;
                }
                match tree.worktrees() {
                    Ok(entries) => {
                        for entry in entries.into_iter().filter(|entry| {
                            !entry.bare && !entry.prunable && entry.path != tree.root_path
                        }) {
                            if flag.load(Ordering::Acquire) {
                                return skipped;
                            }
                            match Worktree::discover(&entry.path) {
                                Ok(other) => publish(other),
                                Err(_) => skipped += 1,
                            }
                        }
                    }
                    Err(_) => skipped += 1,
                }
            }
            skipped
        });
        let flag = self.scan.clone();
        cx.spawn_in(w, async move |view, cx| {
            let mut seen = HashSet::new();
            while let Ok(tree) = receive.recv().await {
                if flag.load(Ordering::Acquire) {
                    return;
                }
                seen.insert(tree.clone());
                if view
                    .update(cx, |this, cx| {
                        // Linux needs both the parent and its Gitlink owner in the initial plan.
                        this.add_tree(tree, refresh_existing, cfg!(not(target_os = "linux")), cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
            let skipped = scan.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if flag.load(Ordering::Acquire) {
                    return;
                }
                this.skipped = Some(skipped);
                let previous_target = this.changes_detail_owner();
                // An unreadable subtree may still own members. Preserve them on a partial rescan.
                let mut removed = BTreeSet::new();
                for (i, m) in this.members.iter_mut().enumerate() {
                    if skipped == 0 && m.present && !seen.contains(&m.tree) {
                        m.present = false;
                        m.applying = m.writing;
                        m.selected_files.clear();
                        m.changes = None;
                        m.counts = None;
                        m.outline = Default::default();
                        m.log = RepoLog::default();
                        m.detail = None;
                        this.overview.selected.remove(&i);
                        removed.insert(m.tree.common_git_dir.clone());
                    }
                }
                for repo in removed {
                    this.refresh_dashboard_repo(repo, cx);
                }
                this.prune_scopes(w, cx);
                this.restore_scope(w, cx);
                if let Some(i) = previous_target.filter(|&i| !this.members[i].present) {
                    this.notice = Some(
                        t!("changes_worktree_removed", target = &this.members[i].name).into_owned(),
                    );
                }
                this.rebuild_tree();
                this.rebuild_log();
                this.rebuild_refs(cx);
                this.monitor_members(None);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn add_tree(
        &mut self,
        tree: Worktree,
        refresh_existing: bool,
        register_watch: bool,
        cx: &mut Context<Self>,
    ) -> usize {
        let (index, added) = if let Some(i) = self.members.iter().position(|m| m.tree == tree) {
            let added = !std::mem::replace(&mut self.members[i].present, true);
            (i, added)
        } else {
            let path = dunce::simplified(&tree.root_path);
            let name = path
                .strip_prefix(dunce::simplified(&self.root))
                .ok()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| path.file_name().map(Path::new).unwrap_or(path))
                .display()
                .to_string();
            self.repository_colors.remember(&tree.common_git_dir);
            self.members.push(Member::new(tree, name));
            (self.members.len() - 1, true)
        };
        if added {
            self.members[index].waiting_for_watch = self.membership.is_some();
            if register_watch {
                self.monitor_members(Some(index));
            }
            self.rebuild_tree();
            cx.notify();
        }
        if added || refresh_existing {
            // Display status as repos are discovered while the watcher builds its plan.
            self.refresh_member(index, cx);
            if !self.members[index].waiting_for_watch {
                self.invalidate_log(index, cx);
                self.refresh_dashboard_repo(self.members[index].tree.common_git_dir.clone(), cx);
            }
        }
        index
    }
    fn monitor_members(&self, arrival: Option<usize>) {
        if let Some(watch) = &self.membership {
            let _ = watch.send((
                self.members
                    .iter()
                    .filter(|m| m.present)
                    .map(|m| m.tree.clone())
                    .collect(),
                arrival.map(|i| self.members[i].tree.clone()),
            ));
        }
    }

    fn changes_detail_owner(&self) -> Option<usize> {
        if self.dashboard || self.entry != Entry::Changes {
            return None;
        }
        self.file
            .as_ref()
            .map(|(i, _, _)| *i)
            .or(self.scope)
            .or(self.commit_owner.filter(|&i| self.members[i].present))
    }

    fn ensure_changes_summary(&mut self, i: usize, cx: &mut Context<Self>) {
        let m = &self.members[i];
        if m.reading != Some(true)
            && m.detail
                .as_ref()
                .is_some_and(|view| !view.read(cx).has_summary())
        {
            self.refresh_member(i, cx);
        }
    }

    fn has_pending_writes(&self, cx: &App) -> bool {
        self.batch.running()
            || self
                .members
                .iter()
                .any(|m| m.applying || m.detail.as_ref().is_some_and(|v| v.read(cx).is_writing()))
    }

    fn refresh_member(&mut self, i: usize, cx: &mut Context<Self>) {
        let visible = self.changes_detail_owner() == Some(i);
        let m = &mut self.members[i];
        if m.reading.is_some()
            || m.writing
            || m.detail
                .as_ref()
                .is_some_and(|view| view.read(cx).is_writing())
        {
            m.pending = true;
            return;
        }
        let with_summary = visible && m.detail.is_some();
        m.reading = Some(with_summary);
        m.pending = false;
        let confirming_stage = m.applying;
        let tree = m.tree.clone();
        let stop = self.stop.clone();
        let work = cx.background_executor().spawn(async move {
            let (list, summary) = if with_summary {
                let (list, summary) = Changes::read_with_list(&tree, &stop)?;
                (list, Some(summary))
            } else {
                (Arc::new(ChangeList::read(&tree, &stop)?), None)
            };
            let outline = Arc::new(changes::Node::from_changes(&list));
            let counts = ChangeCounts::read(&tree, &list);
            Ok::<_, crate::git::GitError>((list, outline, summary, counts))
        });
        cx.spawn(async move |view, cx| {
            let result = work.await;
            let _ = view.update(cx, |this, cx| {
                let m = &mut this.members[i];
                m.reading = None;
                if confirming_stage {
                    m.applying = false;
                }
                if !m.present {
                    return;
                }
                let (head_changed, summary) = match result {
                    Ok((changes, outline, summary, counts)) => {
                        let head_changed = m.changes.as_ref().is_some_and(|old| {
                            old.head() != changes.head() || old.branch() != changes.branch()
                        });
                        m.selected_files.retain(|path| outline.has_file(path));
                        m.outline = outline;
                        m.changes = Some(changes);
                        m.counts = Some(counts);
                        m.error = None;
                        (head_changed, summary)
                    }
                    Err(e) => {
                        m.error = Some(e.to_string());
                        m.changes = None;
                        m.counts = None;
                        m.outline = Default::default();
                        (false, with_summary.then_some(Err(e)))
                    }
                };
                let applying = m.applying;
                if let Some(view) = &m.detail {
                    view.update(cx, |v, cx| {
                        v.set_summary(summary, cx);
                        v.set_tree_writing(applying, cx);
                    });
                }
                let refresh_again = std::mem::take(&mut m.pending);
                if refresh_again {
                    this.refresh_member(i, cx);
                }
                if head_changed {
                    this.invalidate_log(i, cx);
                    this.refresh_dashboard_repo(this.members[i].tree.common_git_dir.clone(), cx);
                }
                this.sync_files_git_status();
                this.rebuild_tree();
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn refresh_changed(&mut self, batch: &RefreshBatch, cx: &mut Context<Self>) {
        self.refresh_inline_blame_after_git(batch, cx);
        self.reload_file_dirs_after_git(batch, cx);
        let mut dashboard_repos = BTreeSet::new();
        for i in 0..self.members.len() {
            let m = &self.members[i];
            if !m.present {
                continue;
            }
            let shared = batch.repositories.contains(&m.tree.common_git_dir);
            if shared || batch.worktree_refs.contains(&m.tree) {
                dashboard_repos.insert(m.tree.common_git_dir.clone());
            }
            if shared || batch.worktrees.contains(&m.tree) {
                if let Some((owner, diff)) = &self.diff
                    && *owner == i
                {
                    diff.update(cx, |v, cx| v.refresh(cx));
                }
                if !m.writing
                    && let Some(view) = &m.detail
                {
                    let visible = self.changes_detail_owner() == Some(i);
                    view.update(cx, |v, cx| v.refresh_preview(visible, cx));
                }
                self.refresh_member(i, cx);
                if shared {
                    self.invalidate_log(i, cx);
                } else {
                    self.invalidate_saved_scopes(i, false);
                }
            }
        }
        for repo in dashboard_repos {
            self.refresh_dashboard_repo(repo, cx);
        }
    }
    fn repository_color(&self, owner: usize) -> u32 {
        self.repository_colors.by_git_dir[&self.members[owner].tree.common_git_dir]
    }

    fn dot(&self, owner: usize) -> Div {
        div()
            .flex_shrink_0()
            .size(px(9.))
            .rounded(px(2.))
            .bg(rgb(self.repository_color(owner)))
    }
    pub(super) fn status(&self, w: &Window, cx: &Context<Self>) -> AnyElement {
        if let Some(notice) = &self.notice {
            return dismissible_notice(
                notice.clone().into(),
                cx.listener(|this, _, _, cx| {
                    this.notice = None;
                    cx.notify();
                }),
            )
            .px_3()
            .into_any_element();
        }
        if let Some(recovery) = self.missing_worktree(cx) {
            return recovery.px_3().into_any_element();
        }
        if !self.dashboard
            && self.entry == Entry::Files
            && let Some(feedback) = self.files_feedback(w, cx)
        {
            return feedback.px_3().into_any_element();
        }
        let current = self
            .scope
            .filter(|_| !self.dashboard)
            .and_then(|i| self.members.get(i));
        let shown = current.map_or(self.root.as_path(), |m| m.tree.root_path.as_path());
        let branch = current
            .and_then(|m| m.changes.as_ref())
            .map(|s| s.branch().to_string_lossy().into_owned())
            .unwrap_or_default();
        let head = current
            .and_then(|m| m.changes.as_ref())
            .and_then(|s| s.head())
            .unwrap_or_default();
        let count = self.members.iter().filter(|m| m.present).count();
        let coverage = if self.dashboard && !self.batch.visible {
            let ready = self
                .members
                .iter()
                .filter(|m| m.present && m.changes.is_some())
                .count();
            (self.skipped.is_none() || ready != count)
                .then(|| t!("dashboard_coverage", ready = ready, total = count).into_owned())
        } else {
            None
        };
        let mut applying = self.members.iter().filter(|m| m.applying);
        let progress = if let Some(member) = applying.next() {
            let count = 1 + applying.count();
            if count == 1 {
                format!("{} · {}", member.name, message("changes_writing"))
            } else {
                t!("folder_batch_writing", count = count).into_owned()
            }
        } else {
            match self.skipped {
                None => message("scanning").to_string(),
                Some(n) if n > 0 => t!("scan_skipped", count = n).into_owned(),
                _ => String::new(),
            }
        };
        let repositories = t!("folder_repos", count = count).into_owned();
        let path = dunce::simplified(shown).display().to_string();
        let label = format!(
            "{path} · {repositories} {progress} {}",
            coverage.as_deref().unwrap_or_default()
        );
        let bar = StatusBar::new()
            .px_3()
            .py_0()
            .h(px(28.))
            .border_color(cx.theme().border)
            .bg(transparent_black())
            .text_size(px(12.))
            .child(Icon::new(IconName::FolderOpen).small().flex_shrink_0())
            .child(
                Label::new(path)
                    .min_w_0()
                    .truncate()
                    .text_color(cx.theme().muted_foreground),
            )
            .when(!branch.is_empty(), |bar| {
                bar.child(
                    Label::new(branch)
                        .min_w_0()
                        .truncate()
                        .text_color(cx.theme().muted_foreground),
                )
            })
            .when(!head.is_empty(), |d| {
                d.child(
                    div()
                        .id("scope-head")
                        .flex_shrink_0()
                        .font_family("monospace")
                        .child(head.chars().take(8).collect::<String>())
                        .tooltip({
                            let id = head.to_owned();
                            move |w, cx| Tooltip::new(id.clone()).build(w, cx)
                        }),
                )
            })
            .when(!progress.is_empty(), |bar| {
                bar.right(
                    Label::new(progress)
                        .min_w_0()
                        .truncate()
                        .text_color(cx.theme().muted_foreground),
                )
            })
            .when_some(coverage, |bar, text| {
                bar.right(
                    Label::new(text)
                        .id("dashboard-coverage")
                        .min_w_0()
                        .truncate()
                        .text_color(cx.theme().muted_foreground),
                )
            })
            .right(
                Label::new(repositories)
                    .flex_shrink_0()
                    .text_color(cx.theme().muted_foreground),
            );
        div()
            .id("folder-status")
            .role(Role::Status)
            .aria_label(label)
            .flex_none()
            .child(bar)
            .into_any_element()
    }
}
impl Render for FolderView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().min_h_0().flex().flex_col().child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(if self.dashboard {
                    self.dashboard_panel(w, cx).into_any_element()
                } else {
                    match self.entry {
                        Entry::Files => self.files_panel(w, cx),
                        Entry::Changes => self.changes_panel(w, cx),
                        Entry::History => self.history_panel(w, cx),
                    }
                }),
        )
    }
}

fn changes_toolbar(
    id: &'static str,
    title: SharedString,
    detail: String,
    cx: &Context<FolderView>,
) -> gpui_kit::base::Toolbar {
    gpui_kit::base::Toolbar::new(id)
        .aria_label(title.clone())
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .h(px(35.))
        .px_3()
        .border_b_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted)
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(detail),
        )
}

#[cfg(test)]
mod tests {
    use super::RepositoryColors;
    use std::{collections::HashSet, path::Path};

    #[test]
    fn repository_colors_are_unique_and_reused_for_the_same_git_directory() {
        let mut colors = RepositoryColors::default();
        let shared = Path::new("project/.git");
        colors.remember(shared);
        let assigned = colors.by_git_dir[shared];
        for i in 1..128 {
            colors.remember(Path::new(&format!("project-{i}/.git")));
            colors.remember(shared);
        }
        assert_eq!(colors.by_git_dir.len(), 128);
        assert_eq!(colors.by_git_dir[shared], assigned);
        assert_eq!(
            colors
                .by_git_dir
                .values()
                .copied()
                .collect::<HashSet<_>>()
                .len(),
            128
        );
    }
}
