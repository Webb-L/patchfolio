use super::*;
use crate::git::diff::FileStatus;
use crate::git::repository::WriteError;
use crate::ui::changes::AdjacentChange;
use crate::ui::context_menu::{self, attach, confirm_target, copy_item, target_item};
use crate::ui::diff::{file_path, file_status};
use crate::ui::theme::{StatusTone, change_file_colors, status_colors};
use gpui_kit::base::{Button as BaseButton, Toolbar};
use gpui_kit::component::{
    Disableable, Selectable,
    checkbox::Checkbox,
    menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    scroll::ScrollableElement,
    tag::Tag,
    tooltip::Tooltip,
};
use std::{collections::BTreeMap, ops::Range};

#[derive(Clone, Copy, Default)]
struct Count {
    files: usize,
    staged: usize,
    pending: usize,
}
impl Count {
    fn add(&mut self, other: Self) {
        self.files += other.files;
        self.staged += other.staged;
        self.pending += other.pending;
    }
}

#[derive(Clone, Copy)]
enum ChangeStatus {
    Tracked(FileStatus),
    Untracked,
}

impl ChangeStatus {
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Tracked(status) => file_status(status),
            Self::Untracked => ("?", "changes_untracked"),
        }
    }

    fn colors(self, dark: bool) -> (Hsla, Hsla) {
        let status = match self {
            Self::Tracked(status) => Some(status),
            Self::Untracked => None,
        };
        change_file_colors(status, dark)
    }
}

#[derive(Default)]
pub(super) struct Node {
    children: BTreeMap<OsString, Node>,
    status: Option<ChangeStatus>,
    count: Count,
}

impl Node {
    pub(super) fn from_changes(changes: &ChangeList) -> Self {
        let mut files = BTreeMap::new();
        for side in [Side::Staged, Side::Unstaged] {
            for change in changes.files(side) {
                let item = change.file();
                let status = if change.is_untracked() {
                    ChangeStatus::Untracked
                } else {
                    ChangeStatus::Tracked(item.status)
                };
                let (count, current) = files.entry(&item.path).or_insert((
                    Count {
                        files: 1,
                        ..Default::default()
                    },
                    status,
                ));
                *current = status;
                if side == Side::Staged {
                    count.staged = 1;
                } else {
                    count.pending = 1;
                }
            }
        }
        let mut root = Self::default();
        for (path, (count, status)) in files {
            root.count.add(count);
            let mut node = &mut root;
            for part in path.iter() {
                node = node.children.entry(part.to_owned()).or_default();
                node.count.add(count);
            }
            node.status = Some(status);
        }
        root
    }

    pub(super) fn file_count(&self) -> usize {
        self.count.files
    }

    pub(super) fn has_file(&self, path: &Path) -> bool {
        path.iter()
            .try_fold(self, |node, part| node.children.get(part))
            .is_some_and(|node| node.status.is_some())
    }

    fn flatten(
        &self,
        owner: usize,
        parent: &Path,
        depth: usize,
        collapsed: &HashSet<(usize, PathBuf)>,
        rows: &mut Vec<TreeRow>,
    ) {
        self.visit_rows(owner, parent, depth, &mut |row| {
            let descend = matches!(row.kind, Kind::Directory)
                && !collapsed.contains(&(owner, row.path.clone()));
            rows.push(row);
            descend
        });
    }

    fn mark_collapsed(&self, owner: usize, collapsed: &mut HashSet<(usize, PathBuf)>) {
        collapsed.insert((owner, PathBuf::new()));
        self.visit_rows(owner, Path::new(""), 1, &mut |row| {
            if matches!(row.kind, Kind::Directory) {
                collapsed.insert((owner, row.path));
                true
            } else {
                false
            }
        });
    }

    fn visit_rows(
        &self,
        owner: usize,
        parent: &Path,
        depth: usize,
        visit: &mut impl FnMut(TreeRow) -> bool,
    ) {
        // Directories come first; chains with a single directory share one row.
        for directories in [true, false] {
            for (name, child) in &self.children {
                if child.children.is_empty() == directories {
                    continue;
                }
                let mut path = parent.join(name);
                let mut node = child;
                while node.status.is_none() && node.children.len() == 1 {
                    let (name, next) = node.children.first_key_value().unwrap();
                    if next.children.is_empty() {
                        break;
                    }
                    path.push(name);
                    node = next;
                }
                let descend = visit(TreeRow {
                    owner,
                    depth,
                    label: path.strip_prefix(parent).unwrap().display().to_string(),
                    path: path.clone(),
                    count: node.count,
                    kind: if directories {
                        Kind::Directory
                    } else {
                        Kind::File(
                            node.status
                                .unwrap_or(ChangeStatus::Tracked(FileStatus::Modified)),
                        )
                    },
                });
                if directories && descend {
                    node.visit_rows(owner, &path, depth + 1, visit);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Repository,
    Directory,
    File(ChangeStatus),
}
#[derive(Clone)]
pub(super) struct TreeRow {
    owner: usize,
    path: PathBuf,
    label: String,
    depth: usize,
    count: Count,
    kind: Kind,
}

impl TreeRow {
    fn contains(&self, path: &Path) -> bool {
        match self.kind {
            Kind::Repository => true,
            Kind::Directory => path.starts_with(&self.path),
            Kind::File(_) => path == self.path,
        }
    }
    fn selected_count(&self, files: &BTreeSet<PathBuf>) -> usize {
        match self.kind {
            Kind::Repository => files.len(),
            Kind::File(_) => usize::from(files.contains(&self.path)),
            Kind::Directory => files
                .range(self.path.clone()..)
                .take_while(|path| self.contains(path))
                .count(),
        }
    }
}

impl Member {
    fn select_files(&mut self, within: impl Fn(&Path) -> bool) {
        if let Some(changes) = &self.changes {
            self.selected_files.extend(
                [Side::Staged, Side::Unstaged]
                    .into_iter()
                    .flat_map(|side| changes.files(side))
                    .map(|change| &change.file().path)
                    .filter(|path| within(path))
                    .cloned(),
            );
        }
    }

    fn selection_busy(&self, cx: &App) -> bool {
        self.applying
            || self
                .detail
                .as_ref()
                .is_some_and(|view| view.read(cx).is_writing())
    }
}

fn selected_positions<'a>(
    changes: &'a ChangeList,
    selected: &'a BTreeSet<PathBuf>,
    side: Side,
) -> impl Iterator<Item = usize> + 'a {
    changes
        .files(side)
        .iter()
        .enumerate()
        .filter_map(|(i, file)| selected.contains(&file.file().path).then_some(i))
}

type FileJob = (usize, String, Arc<ChangeList>, BTreeSet<PathBuf>);

impl FolderView {
    pub(super) fn tree_position(&self) -> Option<(usize, PathBuf)> {
        self.tree_rows
            .get(self.tree_cursor)
            .map(|row| (row.owner, row.path.clone()))
    }

    pub(super) fn restore_tree_position(&mut self, position: Option<(usize, PathBuf)>) {
        self.tree_cursor = position
            .and_then(|(owner, path)| {
                self.tree_rows
                    .iter()
                    .position(|row| row.owner == owner && row.path == path && row.count.files > 0)
                    .or_else(|| {
                        self.tree_rows
                            .iter()
                            .position(|row| row.owner == owner && row.count.files > 0)
                    })
            })
            .unwrap_or(0);
    }

    pub(super) fn rebuild_tree(&mut self) {
        let position = self.tree_position();
        self.tree_rows.clear();
        self.change_total = 0;
        let mut members: Vec<_> = self
            .members
            .iter()
            .enumerate()
            .filter(|(i, m)| m.present && self.scope.is_none_or(|owner| owner == *i))
            .collect();
        members.sort_by(|(_, a), (_, b)| {
            (a.outline.file_count() == 0, &a.name).cmp(&(b.outline.file_count() == 0, &b.name))
        });
        for (i, m) in members {
            let outline = &m.outline;
            self.change_total += outline.count.files;
            self.tree_rows.push(TreeRow {
                owner: i,
                path: PathBuf::new(),
                label: m.name.clone(),
                depth: 0,
                count: outline.count,
                kind: Kind::Repository,
            });
            if !self.collapsed.contains(&(i, PathBuf::new())) {
                outline.flatten(i, Path::new(""), 1, &self.collapsed, &mut self.tree_rows);
            }
        }
        self.restore_tree_position(position);
    }

    fn toggle_node(&mut self, key: (usize, PathBuf), cx: &mut Context<Self>) {
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
        self.rebuild_tree();
        cx.notify();
    }

    fn set_all_collapsed(&mut self, collapse: bool, cx: &mut Context<Self>) {
        let in_scope =
            |i: usize| self.members[i].present && self.scope.is_none_or(|owner| owner == i);
        if collapse {
            for (i, member) in self.members.iter().enumerate() {
                if in_scope(i) && member.outline.file_count() > 0 {
                    member.outline.mark_collapsed(i, &mut self.collapsed);
                }
            }
        } else {
            self.collapsed.retain(|(i, _)| !in_scope(*i));
        }
        self.rebuild_tree();
        if !self.tree_rows.is_empty() {
            self.tree_scroll
                .scroll_to_item(self.tree_cursor, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn selected_members(&self) -> impl Iterator<Item = (usize, &Member)> {
        self.members.iter().enumerate().filter(|(i, m)| {
            m.present
                && m.outline.file_count() > 0
                && !m.selected_files.is_empty()
                && self.scope.is_none_or(|owner| owner == *i)
        })
    }

    fn selected_in_scope(&self) -> usize {
        self.selected_members()
            .map(|(_, m)| m.selected_files.len())
            .sum()
    }

    fn selection_targets(
        &self,
        side: Side,
    ) -> impl Iterator<Item = (usize, &Member, &Arc<ChangeList>)> {
        self.selected_members().filter_map(move |(owner, member)| {
            let changes = member.changes.as_ref()?;
            selected_positions(changes, &member.selected_files, side)
                .next()
                .map(|_| (owner, member, changes))
        })
    }

    fn toggle_all_selected(&mut self, cx: &mut Context<Self>) {
        let select = self.selected_in_scope() < self.change_total;
        for (i, member) in self.members.iter_mut().enumerate() {
            if !member.present || self.scope.is_some_and(|owner| owner != i) {
                continue;
            }
            if select {
                member.select_files(|_| true);
            } else {
                member.selected_files.clear();
            }
        }
        cx.notify();
    }

    fn selection_busy(&self, cx: &Context<Self>) -> bool {
        self.preparing_discard
            || self.members.iter().any(|member| member.writing)
            || self
                .selected_members()
                .any(|(_, member)| member.selection_busy(cx))
    }

    pub(super) fn changes_detail(
        &mut self,
        i: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ChangesView> {
        let m = &mut self.members[i];
        if let Some(detail) = &m.detail {
            return detail.clone();
        }
        let detail = cx.new(|cx| {
            let mut view = ChangesView::new(m.tree.clone(), self.queue.clone(), w, cx);
            view.set_tree_writing(m.applying, cx);
            view
        });
        m.detail = Some(detail.clone());
        cx.subscribe(&detail, |_, _, request: &OpenOrganization, cx| {
            cx.emit(OpenOrganization {
                tree: request.tree.clone(),
                paths: request.paths.clone(),
            });
        })
        .detach();
        cx.subscribe_in(&detail, w, move |this, _, event: &AdjacentChange, w, cx| {
            this.show_adjacent_file(i, event.previous, w, cx);
        })
        .detach();
        detail
    }

    fn show_adjacent_file(
        &mut self,
        owner: usize,
        previous: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((current, path, _)) = &self.file else {
            return;
        };
        if *current != owner || self.dashboard || self.entry != Entry::Changes {
            return;
        }
        let Some(index) = self.tree_rows.iter().position(|row| {
            row.owner == owner && row.path == *path && matches!(row.kind, Kind::File(_))
        }) else {
            return;
        };
        let is_file = |row: &TreeRow| matches!(row.kind, Kind::File(_)) && row.count.files > 0;
        let next = if previous {
            self.tree_rows[..index].iter().rposition(is_file)
        } else {
            self.tree_rows[index + 1..]
                .iter()
                .position(is_file)
                .map(|i| index + 1 + i)
        };
        let Some(index) = next else { return };
        let row = &self.tree_rows[index];
        let (owner, path) = (row.owner, row.path.clone());
        let side = if row.count.pending > 0 {
            Side::Unstaged
        } else {
            Side::Staged
        };
        self.show_file(owner, &path, side, w, cx);
        if self
            .file
            .as_ref()
            .is_some_and(|(i, p, _)| *i == owner && *p == path)
        {
            self.tree_cursor = index;
            self.tree_scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
            if let Some(view) = &self.members[owner].detail {
                view.update(cx, |view, cx| view.enter_from_scroll(previous, w, cx));
            }
        }
    }

    pub(super) fn show_commit_summary(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.scope.is_none() {
            self.commit_owner = Some(i);
        }
        self.file = None;
        let view = self.changes_detail(i, w, cx);
        view.update(cx, |v, cx| v.show_summary(cx));
        self.ensure_changes_summary(i, cx);
        cx.notify();
    }

    pub(super) fn show_file(
        &mut self,
        i: usize,
        path: &Path,
        side: Side,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let member = &mut self.members[i];
        let Some(file) = member
            .changes
            .as_ref()
            .and_then(|set| set.files(side).iter().find(|f| f.file().path == path))
            .cloned()
        else {
            return;
        };
        let view = self.changes_detail(i, w, cx);
        view.update(cx, |v, cx| v.show_folder_file(side, file, cx));
        if self.scope.is_none() {
            self.commit_owner = Some(i);
        }
        self.file = Some((i, path.to_owned(), side));
        self.ensure_changes_summary(i, cx);
        cx.notify();
    }
    fn toggle_selection(&mut self, row: &TreeRow, w: &mut Window, cx: &mut Context<Self>) {
        let m = &mut self.members[row.owner];
        if row.count.files == 0 || m.changes.is_none() {
            return;
        }
        if row.selected_count(&m.selected_files) == row.count.files {
            m.selected_files.retain(|path| !row.contains(path));
        } else if matches!(row.kind, Kind::File(_)) {
            if m.outline.has_file(&row.path) {
                m.selected_files.insert(row.path.clone());
            }
        } else {
            m.select_files(|path| row.contains(path));
        }
        if !m.selected_files.is_empty() && self.changes_detail_owner() != Some(row.owner) {
            self.show_commit_summary(row.owner, w, cx);
        }
        cx.notify();
    }

    fn apply_selection(&mut self, side: Side, cx: &mut Context<Self>) {
        if self.selection_busy(cx) {
            return;
        }
        let jobs: Vec<_> = self
            .selection_targets(side)
            .map(|(owner, member, changes)| {
                (
                    owner,
                    member.name.clone(),
                    changes.clone(),
                    member.selected_files.clone(),
                )
            })
            .collect();
        self.apply_file_jobs(side, jobs, cx);
    }

    fn apply_file_jobs(&mut self, side: Side, jobs: Vec<FileJob>, cx: &mut Context<Self>) {
        let jobs = jobs
            .into_iter()
            .map(|(owner, name, changes, paths)| (owner, name, (changes, paths)))
            .collect();
        self.run_file_jobs(
            jobs,
            move |(changes, selected), stop, queue| {
                let targets: Vec<_> = selected_positions(&changes, &selected, side).collect();
                changes.apply_files(side, &targets, stop, queue)
            },
            None,
            cx,
        );
    }

    fn run_file_jobs<T: Send + 'static>(
        &mut self,
        jobs: Vec<(usize, String, T)>,
        apply: impl Fn(T, &AtomicBool, &RefreshQueue) -> Result<(), (usize, WriteError)>
        + Send
        + 'static,
        success: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        if jobs.is_empty() {
            return;
        }
        self.notice = None;
        for &(owner, ..) in &jobs {
            let member = &mut self.members[owner];
            member.applying = true;
            member.writing = true;
            if let Some(view) = &member.detail {
                view.update(cx, |v, cx| v.set_tree_writing(true, cx));
            }
        }
        let queue = self.queue.clone();
        let stop = self.stop.clone();
        let job = cx.background_executor().spawn(async move {
            jobs.into_iter()
                .map(|(owner, name, target)| (owner, name, apply(target, &stop, &queue)))
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |view, cx| {
            let results = job.await;
            let _ = view.update(cx, |this, cx| {
                let total = results.len();
                let mut errors = Vec::new();
                for (owner, name, result) in results {
                    let member = &mut this.members[owner];
                    member.writing = false;
                    if member.present {
                        // Also refresh after failures that occur before Git takes the write lock.
                        this.queue.refresh_worktree(&member.tree);
                    } else {
                        member.applying = false;
                    }
                    if let Err((n, error)) = result {
                        errors.push(
                            t!(
                                "folder_write_error",
                                repo = name,
                                count = n,
                                reason = error.to_string()
                            )
                            .into_owned(),
                        );
                    }
                }
                if !errors.is_empty() {
                    if total > 1 {
                        errors.insert(
                            0,
                            t!(
                                "folder_batch_partial",
                                completed = total - errors.len(),
                                total = total
                            )
                            .into_owned(),
                        );
                    }
                    this.notice = Some(errors.join("\n"));
                } else if let Some(success) = success {
                    this.notice = Some(message(success).to_string());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn prepare_discard(&mut self, jobs: Vec<FileJob>, w: &mut Window, cx: &mut Context<Self>) {
        if jobs.is_empty() || self.selection_busy(cx) {
            return;
        }
        let scope = self.scope;
        let mut description = message("changes_discard_effect").to_string();
        for (owner, _, changes, paths) in &jobs {
            description.push_str(&format!(
                "\n\n{}",
                self.members[*owner].tree.root_path.display()
            ));
            for file in changes
                .files(Side::Unstaged)
                .iter()
                .filter(|file| file.discardable() && paths.contains(&file.file().path))
            {
                description.push_str(&format!("\n{}", file_path(file.file())));
            }
        }
        self.preparing_discard = true;
        self.notice = None;
        let stop = self.stop.clone();
        let task = cx.background_executor().spawn(async move {
            jobs.into_iter()
                .map(|(owner, name, changes, paths)| {
                    changes
                        .prepare_discard(&paths, &stop)
                        .map(|plan| (owner, name, plan))
                })
                .collect::<Result<Vec<_>, _>>()
        });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.preparing_discard = false;
                cx.notify();
                if this.scope != scope || this.dashboard || this.entry != Entry::Changes {
                    return;
                }
                match result {
                    Ok(jobs) => {
                        let view = cx.entity().downgrade();
                        confirm_target(
                            w,
                            cx,
                            message("changes_discard"),
                            description.into(),
                            move |_, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    if jobs.iter().any(|(owner, ..)| {
                                        let member = &this.members[*owner];
                                        !member.present
                                            || member.writing
                                            || member.selection_busy(cx)
                                    }) {
                                        this.notice = Some(message("changes_stale").to_string());
                                        cx.notify();
                                        return;
                                    }
                                    this.run_file_jobs(
                                        jobs,
                                        |plan, stop, queue| {
                                            if stop.load(Ordering::Acquire) {
                                                return Err((
                                                    0,
                                                    crate::git::GitError::Cancelled.into(),
                                                ));
                                            }
                                            plan.apply(queue).map_err(|error| (0, error))
                                        },
                                        Some("changes_discarded"),
                                        cx,
                                    );
                                });
                            },
                        );
                    }
                    Err(error) => {
                        this.notice = Some(format!("{} · {error}", message("changes_write_error")))
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn change_menu(
        mut menu: PopupMenu,
        view: WeakEntity<Self>,
        tree: &Worktree,
        row: &TreeRow,
        cx: &App,
    ) -> PopupMenu {
        let Some(owner) = view.upgrade() else {
            return menu;
        };
        let this = owner.read(cx);
        let Some(member) = this
            .members
            .get(row.owner)
            .filter(|m| m.present && m.tree == *tree)
        else {
            return menu;
        };
        menu = menu.label(match row.kind {
            Kind::Repository => member.name.clone(),
            _ => row.path.display().to_string(),
        });
        let open_tree = tree.clone();
        let open_path = match row.kind {
            Kind::File(_) => Some(row.path.clone()),
            _ => None,
        };
        menu = menu
            .item(target_item(
                message("menu_open_files"),
                !matches!(
                    row.kind,
                    Kind::File(ChangeStatus::Tracked(FileStatus::Deleted))
                ),
                view.clone(),
                move |this, w, cx| {
                    if !this
                        .members
                        .iter()
                        .any(|member| member.present && member.tree == open_tree)
                    {
                        return false;
                    }
                    this.open_files_target(&open_tree.root_path, open_path.clone(), w, cx);
                    true
                },
            ))
            .item(copy_item(
                message("menu_copy_path"),
                dunce::simplified(&tree.root_path.join(&row.path))
                    .display()
                    .to_string(),
            ));
        if !matches!(row.kind, Kind::File(_)) {
            return menu;
        }
        let Some(snapshot) = member.changes.as_ref() else {
            return menu;
        };
        let has = |side| {
            snapshot
                .files(side)
                .iter()
                .any(|file| file.file().path == row.path)
        };
        let side = if has(Side::Unstaged) {
            Side::Unstaged
        } else {
            Side::Staged
        };
        let diff_tree = tree.clone();
        let diff_path = row.path.clone();
        menu = menu.item(target_item(
            message("changes_review"),
            has(side),
            view.clone(),
            move |this, w, cx| {
                let Some(owner) = this.members.iter().position(|m| {
                    m.present
                        && m.tree == diff_tree
                        && m.changes.as_ref().is_some_and(|set| {
                            set.files(side)
                                .iter()
                                .any(|file| file.file().path == diff_path)
                        })
                }) else {
                    return false;
                };
                this.show_file(owner, &diff_path, side, w, cx);
                true
            },
        ));
        for (side, label) in [
            (Side::Unstaged, "changes_stage_file"),
            (Side::Staged, "changes_unstage_file"),
        ] {
            let path = row.path.clone();
            let tree = tree.clone();
            let snapshot = snapshot.clone();
            menu = menu.item(target_item(
                message(label),
                has(side) && !member.selection_busy(cx) && !member.writing,
                view.clone(),
                move |this, _, cx| {
                    let Some((owner, member)) = this.members.iter().enumerate().find(|(_, m)| {
                        m.present && m.tree == tree && !m.writing && !m.selection_busy(cx)
                    }) else {
                        return false;
                    };
                    if member
                        .changes
                        .as_ref()
                        .is_none_or(|current| !Arc::ptr_eq(current, &snapshot))
                    {
                        return false;
                    }
                    this.apply_file_jobs(
                        side,
                        vec![(
                            owner,
                            member.name.clone(),
                            snapshot.clone(),
                            [path.clone()].into(),
                        )],
                        cx,
                    );
                    true
                },
            ));
        }
        let discardable = snapshot
            .files(Side::Unstaged)
            .iter()
            .any(|file| file.file().path == row.path && file.discardable());
        let path = row.path.clone();
        let snapshot = snapshot.clone();
        let owner = row.owner;
        menu.item(target_item(
            message("changes_discard"),
            discardable && !member.selection_busy(cx) && !member.writing && !this.preparing_discard,
            view,
            move |this, w, cx| {
                let member = &this.members[owner];
                if this.selection_busy(cx)
                    || member.writing
                    || member.selection_busy(cx)
                    || member
                        .changes
                        .as_ref()
                        .is_none_or(|current| !Arc::ptr_eq(current, &snapshot))
                {
                    return false;
                }
                let job = (
                    owner,
                    member.name.clone(),
                    snapshot.clone(),
                    [path.clone()].into(),
                );
                this.prepare_discard(vec![job], w, cx);
                true
            },
        ))
    }

    fn change_rows(&self, range: Range<usize>, w: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        range
            .filter_map(|n| {
                let row = self.tree_rows.get(n)?.clone();
                let m = &self.members[row.owner];
                let key = (row.owner, row.path.clone());
                let collapsed = self.collapsed.contains(&key);
                let selectable = row.count.files > 0;
                let folder = !matches!(row.kind, Kind::File(_));
                let focused = selectable && self.tree_cursor == n && self.tree_focus.is_focused(w);
                let theme = cx.theme();
                let file_colors = match row.kind {
                    Kind::File(status) => Some(status.colors(theme.is_dark())),
                    _ => None,
                };
                let selected = self
                    .file
                    .as_ref()
                    .is_some_and(|(owner, path, _)| *owner == row.owner && path == &row.path);
                let title = match row.kind {
                    Kind::Repository => m.name.clone(),
                    Kind::Directory => format!("{} · {}", m.name, row.path.display()),
                    Kind::File(status) => {
                        format!(
                            "{} · {} · {}",
                            m.name,
                            row.path.display(),
                            message(status.label().1)
                        )
                    }
                };
                let count = row.selected_count(&m.selected_files);
                let selection_name = format!("{} · {title}", message("changes_select_files"));
                let target = row.clone();
                let check = Checkbox::new(("select-node", n))
                    .small()
                    .checked(count > 0 && count == row.count.files)
                    .indeterminate(count > 0 && count < row.count.files)
                    .disabled(!selectable)
                    .accessibility_label(selection_name)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.toggle_selection(&target, w, cx);
                    }));
                let mut line = div()
                    .id(("change-tree-row", n))
                    .role(Role::TreeItem)
                    .aria_level(row.depth + 1)
                    .aria_label(title.clone())
                    .when(selectable && folder, |d| d.aria_expanded(!collapsed))
                    .when(focused, |d| d.aria_active_descendant())
                    .h(px(28.))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl(px(5. + row.depth.min(14) as f32 * 13.))
                    .pr(px(7.))
                    .border_1()
                    .border_color(transparent_black())
                    .when(folder && focused, |d| d.bg(theme.accent))
                    .when(selectable && folder, |d| d.hover(|d| d.bg(theme.accent)))
                    .when_some(file_colors, |d, (bg, _)| {
                        d.bg(bg)
                            .when(focused, |d| d.border_color(theme.ring))
                            .when(selected && !focused, |d| d.border_color(theme.primary))
                            .when(!focused && !selected, |d| {
                                d.hover(|d| d.border_color(theme.input))
                            })
                    })
                    .overflow_hidden();
                if selectable && folder {
                    let toggle = key.clone();
                    line = line.child(
                        Button::new(("twisty", n))
                            .ghost()
                            .xsmall()
                            .icon(if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .accessibility_label(title.clone())
                            .aria_expanded(!collapsed)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_node(toggle.clone(), cx)
                            })),
                    );
                } else {
                    line = line.child(div().w(px(18.)).flex_none());
                }
                line = line.child(check);
                line = match row.kind {
                    Kind::Repository => line.child(self.dot(row.owner)),
                    Kind::Directory => line.child(
                        Icon::new(IconName::Folder)
                            .small()
                            .text_color(cx.theme().muted_foreground),
                    ),
                    Kind::File(status) => {
                        let (symbol, key) = status.label();
                        line.child(
                            div()
                                .id(("file-status", n))
                                .w(px(20.))
                                .flex_none()
                                .text_center()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .when_some(file_colors, |d, (_, fg)| d.text_color(fg))
                                .tooltip(move |w, cx| Tooltip::new(message(key)).build(w, cx))
                                .child(symbol),
                        )
                    }
                };
                let side = if row.count.pending > 0 {
                    Side::Unstaged
                } else {
                    Side::Staged
                };
                let label = div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(!selectable, |d| d.text_color(theme.muted_foreground))
                    .when_some(file_colors, |d, (_, fg)| d.text_color(fg))
                    .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .child(row.label.clone());
                line = if selectable {
                    let click = row.clone();
                    line.child(
                        BaseButton::new(("tree-label", n))
                            .flex_1()
                            .min_w_0()
                            .justify_start()
                            .line_height(px(20.))
                            .accessibility_label(title)
                            // The tree owns navigation and uses Space to toggle selection.
                            .focusable(false)
                            .cursor_pointer()
                            .child(label)
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.tree_cursor = n;
                                w.focus(&this.tree_focus, cx);
                                match click.kind {
                                    Kind::File(_) => {
                                        this.show_file(click.owner, &click.path, side, w, cx)
                                    }
                                    _ => this.toggle_node((click.owner, click.path.clone()), cx),
                                }
                            })),
                    )
                } else {
                    line.child(label)
                };
                if !matches!(row.kind, Kind::File(_)) {
                    line = line.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(row.count.files.to_string()),
                    );
                }
                if matches!(row.kind, Kind::Repository) {
                    if let Some(set) = &m.changes {
                        line = line.child(
                            div()
                                .text_xs()
                                .max_w(px(110.))
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(set.branch().to_string_lossy().into_owned()),
                        );
                    }
                    if m.error.is_some() || m.monitor_error.is_some() {
                        line = line.child(Icon::new(IconName::TriangleAlert).small());
                    }
                }
                if row.count.staged > 0 {
                    let (key, tone) = if row.count.pending == 0 {
                        ("changes_staged", StatusTone::Success)
                    } else {
                        ("changes_partially_staged", StatusTone::Warning)
                    };
                    let status = message(key);
                    let (bg, fg, border) = status_colors(tone, cx.theme().is_dark());
                    line = line.child(
                        div()
                            .id(("stage-status", n))
                            .role(Role::Group)
                            .aria_label(status.clone())
                            .flex_none()
                            .child(Tag::custom(bg, fg, border).small().text_xs().child(status)),
                    );
                }
                let tree = m.tree.clone();
                let view = cx.entity().downgrade();
                Some(
                    attach(line, move |menu, _, cx| {
                        Self::change_menu(menu, view.clone(), &tree, &row, cx)
                    })
                    .into_any_element(),
                )
            })
            .collect()
    }

    fn tree_key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let selectable = self.tree_rows.partition_point(|row| row.count.files > 0);
        if selectable == 0 {
            return;
        }
        let n = self.tree_cursor.min(selectable - 1);
        let row = self.tree_rows[n].clone();
        if context_menu::is_trigger(e) {
            let view = cx.entity().downgrade();
            let tree = self.members[row.owner].tree.clone();
            let anchor = context_menu::list_anchor(&self.tree_scroll, n);
            cx.stop_propagation();
            context_menu::show(w, cx, anchor, move |menu, _, cx| {
                Self::change_menu(menu, view, &tree, &row, cx)
            });
            return;
        }
        let key = (row.owner, row.path.clone());
        let folder = !matches!(row.kind, Kind::File(_));
        self.tree_cursor = match e.keystroke.key.as_str() {
            "up" => n.saturating_sub(1),
            "down" => (n + 1).min(selectable - 1),
            "home" => 0,
            "end" => selectable - 1,
            "left" if folder && !self.collapsed.contains(&key) => {
                self.toggle_node(key, cx);
                n
            }
            "left" => self.tree_rows[..n]
                .iter()
                .rposition(|r| r.owner == row.owner && r.depth < row.depth)
                .unwrap_or(n),
            "right" if folder && self.collapsed.contains(&key) => {
                self.toggle_node(key, cx);
                n
            }
            "right"
                if folder
                    && self
                        .tree_rows
                        .get(n + 1)
                        .is_some_and(|r| r.depth > row.depth) =>
            {
                n + 1
            }
            "enter" if folder => {
                self.toggle_node(key, cx);
                n
            }
            "enter" => {
                self.show_file(
                    row.owner,
                    &row.path,
                    if row.count.pending > 0 {
                        Side::Unstaged
                    } else {
                        Side::Staged
                    },
                    w,
                    cx,
                );
                n
            }
            "space" => {
                self.toggle_selection(&row, w, cx);
                n
            }
            _ => return,
        };
        self.tree_scroll
            .scroll_to_item(self.tree_cursor, ScrollStrategy::Nearest);
        cx.stop_propagation();
        cx.notify();
    }

    fn commit_target_button(&self, current: Option<usize>, cx: &Context<Self>) -> impl IntoElement {
        let owner = cx.entity().downgrade();
        let label = current.map_or_else(
            || message("changes_select_worktree"),
            |i| self.members[i].name.clone().into(),
        );
        Button::new("commit-worktree")
            .ghost()
            .small()
            .icon(assets::IconName::GitBranch)
            .max_w(px(150.))
            .label(label.clone())
            .accessibility_label(format!("{} · {label}", message("changes_commit_target")))
            .on_click(|_, _, _| {})
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, w, cx| {
                let Some(entity) = owner.upgrade() else {
                    return menu;
                };
                for (i, member) in entity
                    .read(cx)
                    .members
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| m.present)
                {
                    let selection = owner.clone();
                    menu = menu.item(
                        PopupMenuItem::new(member.name.clone())
                            .checked(current == Some(i))
                            .on_click(move |_, w, cx| {
                                let _ = selection.update(cx, |this, cx| {
                                    if this.members[i].present {
                                        this.show_commit_summary(i, w, cx);
                                    }
                                });
                            }),
                    );
                }
                menu.max_w((w.viewport_size().width - px(32.)).min(px(420.)))
                    .max_h((w.viewport_size().height * 0.55).min(px(330.)))
                    .scrollable(true)
            })
    }

    fn selection_actions(&self, count: usize, cx: &Context<Self>) -> impl IntoElement {
        let busy = self.selection_busy(cx);
        let worktrees = self.selected_members().count();
        let label = if worktrees > 1 {
            t!(
                "changes_selected_worktrees",
                count = count,
                worktrees = worktrees
            )
        } else {
            t!("changes_selected_count", count = count)
        };
        let label = label.into_owned();
        let mut bar = Toolbar::new("selection-actions")
            .aria_label(label.clone())
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(label);
        for (side, key) in [
            (Side::Unstaged, "changes_stage_selection"),
            (Side::Staged, "changes_unstage_selection"),
        ] {
            let available = self.selection_targets(side).next().is_some();
            bar = bar.child(
                Button::new(key)
                    .small()
                    .label(message(key))
                    .disabled(busy || !available)
                    .on_click(cx.listener(move |this, _, _, cx| this.apply_selection(side, cx))),
            );
        }
        let has_discard = |member: &Member, changes: &ChangeList| {
            changes
                .files(Side::Unstaged)
                .iter()
                .any(|file| file.discardable() && member.selected_files.contains(&file.file().path))
        };
        let available = self
            .selection_targets(Side::Unstaged)
            .any(|(_, member, changes)| has_discard(member, changes));
        bar.child(
            Button::new("changes-discard-selection")
                .small()
                .label(message(if self.preparing_discard {
                    "changes_discard_preparing"
                } else {
                    "changes_discard_selection"
                }))
                .disabled(busy || !available)
                .on_click(cx.listener(move |this, _, w, cx| {
                    let jobs = this
                        .selection_targets(Side::Unstaged)
                        .filter(|(_, member, changes)| has_discard(member, changes))
                        .map(|(owner, member, changes)| {
                            (
                                owner,
                                member.name.clone(),
                                changes.clone(),
                                member.selected_files.clone(),
                            )
                        })
                        .collect();
                    this.prepare_discard(jobs, w, cx);
                })),
        )
    }

    pub(super) fn changes_panel(&mut self, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let owner = self.changes_detail_owner();
        if let Some(i) = owner
            && self.members[i].detail.is_none()
        {
            self.show_commit_summary(i, w, cx);
        }
        let narrow = w.viewport_size().width < px(800.);
        let selected = self.selected_in_scope();
        let actions = (selected > 0).then(|| self.selection_actions(selected, cx));
        let mut tree_header = super::changes_toolbar(
            "changes-tree-toolbar",
            message("changes"),
            t!("folder_files", count = self.change_total).into_owned(),
            cx,
        )
        .child(
            Checkbox::new("tree-select-all")
                .small()
                .label(message("tree_select_all"))
                .accessibility_label(message("tree_select_all"))
                .checked(selected > 0 && selected == self.change_total)
                .indeterminate(selected > 0 && selected < self.change_total)
                .disabled(self.change_total == 0)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_all_selected(cx))),
        );
        for (key, icon, collapse) in [
            (
                "tree_expand_all",
                gpui_kit::assets::IconName::ListChevronsUpDown,
                false,
            ),
            (
                "tree_collapse_all",
                gpui_kit::assets::IconName::ListChevronsDownUp,
                true,
            ),
        ] {
            tree_header = tree_header.child(
                Button::new(key)
                    .ghost()
                    .small()
                    .icon(icon)
                    .disabled(self.change_total == 0)
                    .accessibility_label(message(key))
                    .tooltip(message(key))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_all_collapsed(collapse, cx)),
                    ),
            );
        }
        let mut tree = div()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(cx.theme().sidebar)
            .child(tree_header);
        tree = tree.child(
            div()
                .id("folder-tree-focus")
                .role(Role::Tree)
                .aria_label(message("changes"))
                .track_focus(&self.tree_focus)
                .relative()
                .flex_1()
                .min_h_0()
                .on_key_down(cx.listener(Self::tree_key))
                .child(
                    uniform_list(
                        "folder-change-tree",
                        self.tree_rows.len(),
                        cx.processor(|this, r, w, cx| this.change_rows(r, w, cx)),
                    )
                    .size_full()
                    .track_scroll(&self.tree_scroll),
                )
                .vertical_scrollbar(&self.tree_scroll),
        );
        let detail = self.file.as_ref().and_then(|(i, path, _)| {
            self.members[*i]
                .detail
                .clone()
                .map(|view| (*i, path.as_path(), view))
        });
        let detail = detail.or_else(|| {
            let i = owner?;
            Some((i, Path::new(""), self.members[i].detail.clone()?))
        });
        let right = if let Some((i, path, view)) = detail {
            let member = &self.members[i];
            let target = dunce::simplified(&member.tree.root_path)
                .display()
                .to_string();
            let showing_file = self.file.is_some();
            let mut bar = super::changes_toolbar(
                "changes-worktree",
                message(if showing_file {
                    "changes_review"
                } else {
                    "changes_commit"
                }),
                target.clone(),
                cx,
            );
            if view.read(cx).needs_recovery()
                || member
                    .counts
                    .as_ref()
                    .is_some_and(|counts| counts.conflicts > 0)
            {
                let request = OpenOperations {
                    conflict: showing_file.then(|| path.to_owned()),
                    ..OpenOperations::new(member.tree.clone())
                };
                bar = bar.child(
                    Button::new("resolve-worktree-conflicts")
                        .small()
                        .label(message("git_recover"))
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(request.clone()))),
                );
            }
            if self.scope.is_none() && self.target_count() > 1 {
                bar = bar.child(self.commit_target_button(Some(i), cx));
            }
            if let Some(set) = &member.changes {
                for (side, key) in [
                    (Side::Unstaged, "changes_unstaged"),
                    (Side::Staged, "changes_staged"),
                ] {
                    if set.files(side).iter().any(|f| f.file().path == *path) {
                        let path = path.to_owned();
                        let selected = self
                            .file
                            .as_ref()
                            .is_some_and(|(_, _, current)| *current == side);
                        bar = bar.child(
                            Button::new(key)
                                .ghost()
                                .small()
                                .label(message(key))
                                .selected(selected)
                                .toggled(selected)
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.show_file(i, &path, side, w, cx)
                                })),
                        );
                    }
                }
            }
            bar = bar.when(showing_file, |bar| {
                bar.child(
                    Button::new("close-folder-file")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .accessibility_label(message("back"))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.show_commit_summary(i, w, cx);
                        })),
                )
            });
            div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(bar.tooltip(move |w, cx| Tooltip::new(target.clone()).build(w, cx)))
                .children(actions)
                .child(view)
        } else {
            let targets = self.target_count() > 0;
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    super::changes_toolbar(
                        "changes-empty-toolbar",
                        message("changes_review"),
                        String::new(),
                        cx,
                    )
                    .when(targets, |bar| {
                        bar.child(self.commit_target_button(None, cx))
                    }),
                )
                .children(actions)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .p_3()
                        .text_color(cx.theme().muted_foreground)
                        .child(message(if targets {
                            "changes_pick_target"
                        } else if self.skipped.is_none() {
                            "scanning"
                        } else {
                            "no_repos"
                        })),
                )
                .when(targets, |panel| {
                    panel.child(
                        div()
                            .flex_none()
                            .p_3()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .text_color(cx.theme().muted_foreground)
                            .child(message("changes_commit_target_required")),
                    )
                })
        };
        self.split(
            if narrow {
                super::layout::Pane::StackedChanges
            } else {
                super::layout::Pane::Changes
            },
            tree.flex_1().into_any_element(),
            right.into_any_element(),
            w,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{ChangeList, Kind, Node, Side, selected_positions};
    use crate::git::{
        repository::{RefreshQueue, Worktree},
        support::GitFixture,
    };
    use std::{
        collections::{BTreeSet, HashSet},
        fs,
        path::{Path, PathBuf},
        sync::atomic::AtomicBool,
    };

    #[test]
    fn clicked_file_stages_only_its_path_even_with_a_different_tree_selection() {
        let fixture = GitFixture::new();
        fs::write(fixture.repo.join("chosen.txt"), "chosen").unwrap();
        fs::write(fixture.repo.join("clicked.txt"), "clicked").unwrap();
        let tree = Worktree::discover(&fixture.repo).unwrap();
        let cancel = AtomicBool::default();
        let changes = ChangeList::read(&tree, &cancel).unwrap();
        let side = Side::Unstaged;
        let current_selection = [PathBuf::from("chosen.txt")].into();
        let actual_target = [PathBuf::from("clicked.txt")].into();
        let rows: Vec<_> = selected_positions(&changes, &actual_target, side).collect();
        assert_ne!(
            rows,
            selected_positions(&changes, &current_selection, side).collect::<Vec<_>>()
        );
        let (queue, _) = RefreshQueue::channel();
        changes.apply_files(side, &rows, &cancel, &queue).unwrap();
        assert_eq!(
            fixture.git(&fixture.repo, ["diff", "--cached", "--name-only"]),
            b"clicked.txt\n"
        );
    }
    #[test]
    fn mixed_index_counts_once_and_single_child_directories_collapse() {
        let f = GitFixture::new();
        let p = f.repo.join("a/b/c.txt");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "index").unwrap();
        f.git(&f.repo, ["add", "a/b/c.txt"]);
        fs::write(p, "worktree").unwrap();
        let changes = ChangeList::read(
            &Worktree::discover(&f.repo).unwrap(),
            &AtomicBool::default(),
        )
        .unwrap();
        let node = Node::from_changes(&changes);
        let mut rows = vec![];
        node.flatten(1, Path::new(""), 1, &HashSet::new(), &mut rows);
        assert_eq!(
            (node.count.files, node.count.staged, node.count.pending),
            (1, 1, 1)
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].path, Path::new("a/b"));
        assert!(matches!(rows[1].kind, Kind::File(_)));
        let selected = BTreeSet::from(["a/b/c.txt".into(), "a/b2/other.txt".into()]);
        assert_eq!(rows[0].selected_count(&selected), 1);
        assert_eq!(rows[1].selected_count(&selected), 1);
        assert!(node.has_file(Path::new("a/b/c.txt")));
        assert!(!node.has_file(Path::new("a/b")));
        rows.clear();
        node.flatten(
            1,
            Path::new(""),
            1,
            &HashSet::from([(1, "a/b".into())]),
            &mut rows,
        );
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn folding_a_worktree_keeps_nested_directories_folded_when_the_root_reopens() {
        let fixture = GitFixture::new();
        for path in ["src/a/one.txt", "src/b/two.txt"] {
            let path = fixture.repo.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "change").unwrap();
        }
        let changes = ChangeList::read(
            &Worktree::discover(&fixture.repo).unwrap(),
            &AtomicBool::default(),
        )
        .unwrap();
        let outline = Node::from_changes(&changes);
        let other_worktree = (2, PathBuf::from("src"));
        let mut collapsed = HashSet::from([other_worktree.clone(), (1, PathBuf::new())]);

        outline.mark_collapsed(1, &mut collapsed);
        assert!(collapsed.contains(&other_worktree));
        assert!(collapsed.contains(&(1, PathBuf::from("src/a"))));
        assert!(collapsed.contains(&(1, PathBuf::from("src/b"))));

        collapsed.remove(&(1, PathBuf::new()));
        let mut rows = vec![];
        outline.flatten(1, Path::new(""), 1, &collapsed, &mut rows);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, Path::new("src"));
    }
}
