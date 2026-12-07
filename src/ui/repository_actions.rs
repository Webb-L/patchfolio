use super::{
    LatestGitRead, Page, Workspace,
    conflicts::OpenOperations,
    context_menu::{attach, confirm_target, copy_item, target_item},
    credentials::{CredentialsDialogOptions, CredentialsTab, open_credentials_dialog},
    heading, message, panel_feedback,
};
use crate::git::{
    GitError, Mode, Progress,
    credentials::{self, CredentialTarget, TransportKind},
    refs::{RefAction, RefState},
    repository::{RefreshBatch, RefreshQueue, Worktree, WriteError},
    sparse::{
        SparseBlocker, SparseBlockerKind, SparseChange, SparseFailure, SparseMode, SparsePlan,
        SparseState,
    },
    submodules::{
        self, Submodule, SubmoduleAction, SubmoduleError, SubmoduleOutcome, SubmoduleResult,
    },
};
use gpui_kit::{
    base::{Toolbar, ToolbarGroup},
    component::{
        ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        form::Field as FormField,
        input::{Input, InputState},
        label::Label,
        pagination::Pagination,
        scroll::ScrollableElement,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use rust_i18n::t;
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Init,
    Clone,
    Create,
    Switch,
    Rename,
    Delete,
    Add,
    Edit,
    Remove,
    Fetch,
    Pull,
    Push,
    Submodules,
    Sparse,
}

impl Action {
    const GROUPS: [(&str, &[Self]); 4] = [
        ("worktree", &[Self::Submodules, Self::Sparse]),
        ("repo_group_repository", &[Self::Init, Self::Clone]),
        (
            "repo_group_branches",
            &[Self::Create, Self::Switch, Self::Rename, Self::Delete],
        ),
        (
            "repo_group_remotes",
            &[
                Self::Add,
                Self::Edit,
                Self::Remove,
                Self::Fetch,
                Self::Pull,
                Self::Push,
            ],
        ),
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Init => "repo_init",
            Self::Clone => "repo_clone",
            Self::Create => "repo_branch_create",
            Self::Switch => "repo_branch_switch",
            Self::Rename => "repo_branch_rename",
            Self::Delete => "repo_branch_delete",
            Self::Add => "repo_remote_add",
            Self::Edit => "repo_remote_edit",
            Self::Remove => "repo_remote_remove",
            Self::Fetch => "repo_fetch",
            Self::Pull => "repo_pull",
            Self::Push => "repo_push",
            Self::Submodules => "submodules",
            Self::Sparse => "sparse_checkout",
        }
    }

    fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Init => &["repo_destination"],
            Self::Clone => &["repo_source", "repo_destination"],
            Self::Create => &["repo_new_branch", "repo_start"],
            Self::Switch | Self::Delete => &["repo_local_branch"],
            Self::Rename => &["repo_local_branch", "repo_new_branch"],
            Self::Add | Self::Edit => &["repo_remote", "repo_address"],
            Self::Remove | Self::Fetch => &["repo_remote"],
            Self::Pull | Self::Push => &["repo_remote", "repo_remote_branch"],
            Self::Submodules | Self::Sparse => &[],
        }
    }

    fn setup(self) -> bool {
        matches!(self, Self::Init | Self::Clone)
    }

    fn mutation(self, first: OsString, second: OsString) -> RefAction {
        match self {
            Self::Create => RefAction::CreateBranch {
                name: first,
                start: second,
            },
            Self::Switch => RefAction::SwitchBranch(first),
            Self::Rename => RefAction::RenameBranch {
                name: first,
                new_name: second,
            },
            Self::Delete => RefAction::DeleteBranch(first),
            Self::Add => RefAction::AddRemote {
                name: first,
                address: second,
            },
            Self::Edit => RefAction::SetRemote {
                name: first,
                address: second,
            },
            Self::Remove => RefAction::RemoveRemote(first),
            Self::Fetch => RefAction::Fetch(first),
            Self::Pull => RefAction::Pull {
                remote: first,
                branch: second,
            },
            Self::Push => RefAction::Push {
                remote: first,
                branch: second,
            },
            Self::Init | Self::Clone | Self::Submodules | Self::Sparse => {
                unreachable!("handled by its own form")
            }
        }
    }
}

enum Status {
    Idle,
    Confirm,
    PickerFailed,
    Running(Option<Progress>),
    Done,
    Failed(WriteError),
}

struct OpenDestination(PathBuf);

struct Field {
    input: Entity<InputState>,
    original: Option<(OsString, SharedString)>,
}

impl Field {
    fn value(&self, cx: &App) -> OsString {
        let text = self.input.read(cx).value();
        self.original
            .as_ref()
            .filter(|(_, shown)| *shown == text)
            .map(|(native, _)| native.clone())
            .unwrap_or_else(|| OsString::from(text.as_str()))
    }

    fn set(&mut self, value: OsString, w: &mut Window, cx: &mut App) {
        self.input.update(cx, |input, cx| {
            input.set_value(value.to_string_lossy().into_owned(), w, cx)
        });
        self.original = Some((value, self.input.read(cx).value()));
    }
}

pub(super) struct RepositoryActions {
    owner: WeakEntity<Workspace>,
    tree: Option<Worktree>,
    refresh: RefreshQueue,
    state: Option<RefState>,
    load_error: Option<GitError>,
    loading: bool,
    picking: bool,
    action: Action,
    fields: Vec<Field>,
    status: Status,
    scope: String,
    recover_path: Option<PathBuf>,
    submodules: SubmoduleView,
    sparse: SparseView,
}

struct SubmoduleView {
    read: LatestGitRead,
    rows: Vec<Submodule>,
    selected: BTreeSet<PathBuf>,
    error: Option<GitError>,
    stop: Option<Arc<AtomicBool>>,
    stop_focus: FocusHandle,
    action_focus: [FocusHandle; 3],
    reports: Vec<(Role, SharedString)>,
    progress: Option<Progress>,
}

struct SparseView {
    read: LatestGitRead,
    checking: bool,
    writing: bool,
    state: Option<Arc<SparseState>>,
    selected: BTreeSet<PathBuf>,
    page: usize,
    reports: Vec<(Role, SharedString)>,
    load_error: Option<String>,
    entry_focus: FocusHandle,
    action_focus: [FocusHandle; 2],
    reload_focus: FocusHandle,
    directory_focus: [FocusHandle; SPARSE_CHOICES_PER_PAGE],
    scroll: ScrollHandle,
}

const SPARSE_CHOICES_PER_PAGE: usize = 30;

const SUBMODULE_ACTIONS: [SubmoduleAction; 3] = [
    SubmoduleAction::Init,
    SubmoduleAction::Sync,
    SubmoduleAction::Update,
];

impl EventEmitter<OpenDestination> for RepositoryActions {}
impl EventEmitter<OpenOperations> for RepositoryActions {}

impl Workspace {
    fn activate_action_target(
        &mut self,
        tree: &Worktree,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(folder) = self.active_folder().map(|view| view.read(cx)) else {
            return false;
        };
        if !folder.targets().any(|(candidate, _)| candidate == tree) {
            return false;
        }
        if self.organizing_target {
            let request = folder.organization_request(tree.clone());
            self.open_organization(&request, w, cx);
        } else {
            self.manage_tree(Some(tree.clone()), w, cx);
        }
        true
    }

    pub(super) fn manage_repository(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.organizing_target = false;
        let tree = self
            .active_folder()
            .and_then(|f| f.read(cx).action_target());
        if tree.is_none()
            && self
                .active_folder()
                .is_some_and(|f| f.read(cx).target_count() > 1)
        {
            self.show(Page::ActionTarget, w, cx);
            return;
        }
        self.manage_tree(tree, w, cx);
    }

    pub(super) fn action_targets(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut list = div()
            .w_full()
            .max_w(px(800.))
            .mx_auto()
            .flex()
            .flex_col()
            .p_5()
            .child(
                div()
                    .pb_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(heading("action-target-heading", "switch_action_target")),
            );
        if let Some(folder) = self.active_folder() {
            for (i, (tree, name)) in folder.read(cx).targets().enumerate() {
                let tree = tree.clone();
                let path = dunce::simplified(&tree.root_path).display().to_string();
                let click = tree.clone();
                let button = Button::new(("action-target", i))
                    .ghost()
                    .w_full()
                    .h_auto()
                    .min_h(px(56.))
                    .px_2()
                    .py_2()
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_3()
                            .child(div().flex_none().child(Icon::new(IconName::Folder)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .items_start()
                                    .child(
                                        div()
                                            .w_full()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(name.to_owned()),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .truncate()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(path.clone()),
                                    ),
                            )
                            .child(div().flex_none().child(Icon::new(IconName::ChevronRight))),
                    )
                    .tooltip(path.clone())
                    .accessibility_label(path.clone())
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.activate_action_target(&click, w, cx);
                    }));
                let view = cx.entity().downgrade();
                let row = attach(button, move |menu, _, _| {
                    let tree = tree.clone();
                    menu.item(target_item(
                        message("switch_action_target"),
                        true,
                        view.clone(),
                        move |this, w, cx| this.activate_action_target(&tree, w, cx),
                    ))
                    .item(copy_item(message("menu_copy_path"), path.clone()))
                });
                list = list.child(
                    div()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(row),
                );
            }
        }
        div()
            .id("action-targets")
            .flex_1()
            .min_h_0()
            .w_full()
            .child(list)
            .overflow_y_scrollbar()
    }

    fn manage_tree(&mut self, tree: Option<Worktree>, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = &self.actions
            && form.read(cx).tree == tree
        {
            form.update(cx, |this, cx| this.reload_workflow(cx));
            self.show(Page::RepositoryActions, w, cx);
            return;
        }
        let owner = cx.entity().downgrade();
        let form = cx.new(|cx| RepositoryActions::new(owner, tree, self.refresh.clone(), w, cx));
        cx.subscribe_in(&form, w, |this, _, event: &OpenDestination, w, cx| {
            this.show(Page::Workspace, w, cx);
            this.open(event.0.clone(), super::RepositoryDestination::Add, w, cx);
            this.created = Some(event.0.clone());
            this.actions = None;
        })
        .detach();
        cx.observe(&form, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&form, w, |this, _, request: &OpenOperations, w, cx| {
            this.open_operations(request, w, cx);
        })
        .detach();
        self.actions = Some(form);
        self.show(Page::RepositoryActions, w, cx);
    }
}

impl RepositoryActions {
    fn choose_reference_target(
        &mut self,
        action: Action,
        name: &OsStr,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.running() || self.loading {
            return false;
        }
        let Some(state) = &self.state else {
            return false;
        };
        let (field, value, address) = match action {
            Action::Create if state.references().any(|reference| reference == name) => {
                (1, name.to_owned(), None)
            }
            Action::Switch | Action::Rename | Action::Delete
                if state.references().any(|reference| reference == name)
                    && (action != Action::Delete
                        || state.current.branch.as_deref() != Some(name)) =>
            {
                let Some(branch) = local_reference_name(name) else {
                    return false;
                };
                (0, branch.to_owned(), None)
            }
            Action::Add
            | Action::Edit
            | Action::Remove
            | Action::Fetch
            | Action::Pull
            | Action::Push
                if state.remotes().any(|remote| remote == name) =>
            {
                let address = if action == Action::Edit {
                    state.fetch_address(name)
                } else {
                    None
                };
                (0, name.to_owned(), address)
            }
            _ => return false,
        };
        self.choose(action, w, cx);
        self.fields[field].set(value, w, cx);
        if let Some(address) = address {
            self.fields[1].set(address, w, cx);
        }
        let focus = if matches!(action, Action::Create | Action::Rename | Action::Edit) {
            usize::from(action != Action::Create)
        } else {
            field
        };
        self.fields[focus]
            .input
            .read(cx)
            .focus_handle(cx)
            .focus(w, cx);
        true
    }

    fn new(
        owner: WeakEntity<Workspace>,
        tree: Option<Worktree>,
        refresh: RefreshQueue,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let action = if tree.is_some() {
            Action::Fetch
        } else {
            Action::Init
        };
        let mut this = Self {
            owner,
            tree,
            refresh,
            action,
            state: None,
            load_error: None,
            loading: false,
            picking: false,
            fields: Vec::new(),
            status: Status::Idle,
            scope: String::new(),
            recover_path: None,
            submodules: SubmoduleView {
                read: LatestGitRead::default(),
                rows: Vec::new(),
                selected: BTreeSet::new(),
                error: None,
                stop: None,
                stop_focus: cx.focus_handle().tab_stop(true),
                action_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
                reports: Vec::new(),
                progress: None,
            },
            sparse: SparseView {
                read: LatestGitRead::default(),
                checking: false,
                writing: false,
                state: None,
                selected: BTreeSet::new(),
                page: 1,
                reports: Vec::new(),
                load_error: None,
                entry_focus: cx.focus_handle().tab_stop(true),
                action_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
                reload_focus: cx.focus_handle().tab_stop(true),
                directory_focus: std::array::from_fn(|_| cx.focus_handle()),
                scroll: ScrollHandle::new(),
            },
        };
        for (index, focus) in this.sparse.directory_focus.iter().enumerate() {
            cx.on_focus_in(focus, w, move |this, _, cx| {
                // The page heading and feedback are the first two children.
                this.sparse.scroll.scroll_to_item(index + 2);
                cx.notify();
            })
            .detach();
        }
        cx.on_focus(&this.sparse.entry_focus, w, |this, _, cx| {
            this.sparse.scroll.scroll_to_top_of_item(0);
            cx.notify();
        })
        .detach();
        this.choose(action, w, cx);
        this.reload(cx);
        this
    }

    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        self.reload_workflow(cx);
        let Some(tree) = self.tree.clone() else {
            return;
        };
        self.loading = true;
        let task = cx
            .background_executor()
            .spawn(async move { RefState::read(&tree) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(state) => {
                        this.state = Some(state);
                        this.load_error = None;
                    }
                    Err(error) => {
                        this.state = None;
                        this.load_error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn running(&self) -> bool {
        self.picking
            || matches!(self.status, Status::Running(_))
            || self.submodules.stop.is_some()
            || self.sparse.writing
    }

    pub(super) fn cancel_workflow_reads(&mut self) {
        self.submodules.read.cancel();
        self.sparse.read.cancel();
        self.sparse.checking = false;
    }

    pub(super) fn refresh_workflows(&mut self, batch: &RefreshBatch, cx: &mut Context<Self>) {
        if !self.running()
            && self.tree.as_ref().is_some_and(|tree| {
                batch.worktrees.contains(tree)
                    || batch.worktree_refs.contains(tree)
                    || batch.repositories.contains(&tree.common_git_dir)
            })
        {
            self.reload_workflow(cx);
        }
    }

    pub(super) fn reload_workflow(&mut self, cx: &mut Context<Self>) {
        match self.action {
            Action::Submodules => self.reload_submodules(cx),
            Action::Sparse => self.reload_sparse(cx),
            _ => {}
        }
    }

    fn choose(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        self.cancel_workflow_reads();
        self.action = action;
        self.reload_workflow(cx);
        if action == Action::Sparse {
            let focus = self.sparse.entry_focus.clone();
            w.on_next_frame(move |w, cx| focus.focus(w, cx));
        }
        self.status = Status::Idle;
        self.scope.clear();
        self.recover_path = None;
        self.fields = action
            .fields()
            .iter()
            .map(|&key| {
                let value = match key {
                    "repo_start" => "HEAD",
                    "repo_remote" if action != Action::Add => self
                        .state
                        .as_ref()
                        .and_then(|s| s.remotes().next())
                        .and_then(OsStr::to_str)
                        .unwrap_or("origin"),
                    "repo_remote_branch" => self
                        .state
                        .as_ref()
                        .and_then(|s| s.current.branch.as_deref())
                        .and_then(OsStr::to_str)
                        .and_then(|s| s.strip_prefix("refs/heads/"))
                        .unwrap_or(""),
                    _ => "",
                };
                let input = cx.new(|cx| {
                    InputState::new(w, cx)
                        .default_value(value.to_owned())
                        .masked(matches!(key, "repo_source" | "repo_address"))
                });
                Field {
                    input,
                    original: None,
                }
            })
            .collect();
        cx.notify();
    }

    fn pick_path(
        &mut self,
        index: usize,
        directories_only: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = cx.prompt_for_paths(PathPromptOptions {
            files: !directories_only,
            directories: true,
            multiple: false,
            prompt: Some(message("repo_choose_path")),
        });
        self.picking = true;
        cx.spawn_in(w, async move |this, cx| {
            let result = result.await;
            let _ = this.update_in(cx, |this, w, cx| {
                this.picking = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            this.fields[index].set(path.into_os_string(), w, cx);
                        }
                    }
                    Ok(Ok(None)) => (),
                    _ => this.status = Status::PickerFailed,
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.running() || self.loading || (!self.action.setup() && self.state.is_none()) {
            return;
        }
        let action = self.action;
        let mut values = self.fields.iter().map(|f| f.value(cx));
        let first = values.next().expect("action has a field");
        let second = values.next().unwrap_or_default();
        self.scope = if action.setup() {
            let target = if action == Action::Init {
                &first
            } else {
                &second
            };
            if std::path::Path::new(target).is_absolute() {
                target.to_string_lossy().into_owned()
            } else {
                String::new()
            }
        } else if let Some(state) = &self.state {
            let mut parts = vec![state.tree.root_path.display().to_string()];
            if let Some(branch) = &state.current.branch {
                parts.push(branch.to_string_lossy().into_owned());
            }
            if state.remotes().any(|r| r == first) {
                parts.push(first.to_string_lossy().into_owned());
            }
            parts.join(" · ")
        } else {
            String::new()
        };
        let state = self.state.clone();
        let queue = self.refresh.clone();
        self.status = Status::Running(None);
        self.recover_path = None;
        let (send, events) = async_channel::bounded(1);
        let task = cx.background_executor().spawn(async move {
            let progress = move |event| {
                let _ = send.try_send(event);
            };
            if action.setup() {
                let target = PathBuf::from(if action == Action::Init {
                    &first
                } else {
                    &second
                });
                let result = if action == Action::Init {
                    Worktree::init(&target)
                } else {
                    Worktree::clone_from(&first, &target, progress)
                };
                let recover = if result.is_err() && target.is_absolute() {
                    Worktree::discover(&target)
                        .ok()
                        .filter(|tree| target.canonicalize().is_ok_and(|p| p == tree.root_path))
                        .map(|t| t.root_path)
                } else {
                    None
                };
                (
                    result
                        .map(|tree| Some(tree.root_path))
                        .map_err(WriteError::from),
                    recover,
                )
            } else {
                let result = state.expect("loaded state").apply(
                    &action.mutation(first, second),
                    &queue,
                    progress,
                );
                (result.map(|()| None), None)
            }
        });
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let _ = this.update(cx, |this, cx| {
                    this.status = Status::Running(Some(event));
                    cx.notify();
                });
            }
            let (result, recover) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.recover_path = recover;
                match result {
                    Ok(path) => {
                        this.status = Status::Done;
                        if let Some(path) = path {
                            cx.emit(OpenDestination(path));
                        }
                    }
                    Err(error) => this.status = Status::Failed(error),
                }
                if !action.setup() {
                    this.reload(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reload_submodules(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else {
            return;
        };
        if self.submodules.stop.is_some() {
            return;
        }
        let request = self.submodules.read.start();
        let cancel = request.clone();
        let task = cx
            .background_executor()
            .spawn(async move { Submodule::read(&tree, Mode::OfflineBackgroundRead(&cancel)) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if !this.submodules.read.finish(&request) {
                    return;
                }
                let submodules = &mut this.submodules;
                match result {
                    Ok(rows) => {
                        submodules
                            .selected
                            .retain(|path| rows.iter().any(|row| &row.path == path));
                        submodules.rows = rows;
                        submodules.error = None;
                    }
                    Err(error) => submodules.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_submodules(&self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else {
            return;
        };
        let action = SUBMODULE_ACTIONS[index];
        let selected = self
            .submodules
            .rows
            .iter()
            .filter(|row| self.submodules.selected.contains(&row.path))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty()
            || self.running()
            || self.submodules.read.pending()
            || self.submodules.error.is_some()
        {
            return;
        }
        let mut scope = tree.root_path.display().to_string();
        for row in &selected {
            scope.push_str(&format!(
                "\n\n{}\n{}\n{}",
                row.path.display(),
                module_address(row, action),
                module_recorded(row)
            ));
        }
        let owner = self.owner.clone();
        let view = cx.entity().downgrade();
        confirm_target(
            w,
            cx,
            message(submodule_action_key(action)),
            scope.into(),
            move |w, cx| {
                let valid = owner.upgrade().is_some_and(|owner| {
                    let workspace = owner.read(cx);
                    workspace.page == Page::RepositoryActions
                        && workspace
                            .actions
                            .as_ref()
                            .is_some_and(|actions| actions.entity_id() == view.entity_id())
                });
                if valid {
                    let _ = view.update(cx, |this, cx| {
                        this.run_submodules(tree, index, selected, w, cx)
                    });
                }
            },
        );
    }

    fn run_submodules(
        &mut self,
        tree: Worktree,
        index: usize,
        selected: Vec<Submodule>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running() {
            return;
        }
        let view = &mut self.submodules;
        view.reports.clear();
        if self.tree.as_ref() != Some(&tree)
            || self.action != Action::Submodules
            || view.error.is_some()
            || view.read.pending()
            || !view
                .rows
                .iter()
                .filter(|row| view.selected.contains(&row.path))
                .eq(&selected)
        {
            view.reports.push((Role::Alert, message("repo_stale")));
            cx.notify();
            return;
        }
        let stop = Arc::<AtomicBool>::default();
        view.stop = Some(stop.clone());
        view.progress = None;
        let focus = view.stop_focus.clone();
        let action = SUBMODULE_ACTIONS[index];
        let queue = self.refresh.clone();
        let (events, receiver) = async_channel::unbounded();
        let task = cx.background_executor().spawn(async move {
            submodules::apply(
                &tree,
                action,
                &selected,
                &queue,
                &stop,
                |progress| {
                    let _ = events.try_send(Ok(progress));
                },
                |result| {
                    let _ = events.try_send(Err(submodule_report(result, action)));
                },
            );
        });
        cx.spawn_in(w, async move |this, cx| {
            while let Ok(event) = receiver.recv().await {
                let _ = this.update_in(cx, |this, _, cx| {
                    let submodules = &mut this.submodules;
                    match event {
                        Ok(progress) => submodules.progress = Some(progress),
                        Err(report) => {
                            submodules.progress = None;
                            submodules.reports.push(report);
                        }
                    }
                    cx.notify();
                });
            }
            task.await;
            let _ = this.update_in(cx, |this, w, cx| {
                let submodules = &mut this.submodules;
                submodules.stop = None;
                if submodules.stop_focus.is_focused(w) {
                    submodules.action_focus[index].focus(w, cx);
                }
                this.reload_submodules(cx);
            });
        })
        .detach();
        let view = cx.entity().downgrade();
        w.on_next_frame(move |w, cx| {
            if view
                .upgrade()
                .is_some_and(|view| view.read(cx).submodules.stop.is_some())
            {
                w.focus(&focus, cx);
            }
        });
        cx.notify();
    }

    fn render_submodules(&self, mut panel: Stateful<Div>, cx: &mut Context<Self>) -> Div {
        let submodules = &self.submodules;
        let running = submodules.stop.is_some();
        let loading = submodules.read.pending();
        let unavailable = running || loading || submodules.error.is_some();
        let mut toolbar = Toolbar::new("submodule-actions")
            .aria_label(message("submodules"))
            .flex()
            .flex_wrap()
            .gap_2();
        for (index, action) in SUBMODULE_ACTIONS.into_iter().enumerate() {
            let key = submodule_action_key(action);
            toolbar = toolbar.child(
                Button::new(key)
                    .label(message(key))
                    .track_focus(&submodules.action_focus[index])
                    .disabled(unavailable || submodules.selected.is_empty())
                    .on_click(
                        cx.listener(move |this, _, w, cx| this.confirm_submodules(index, w, cx)),
                    ),
            );
        }
        toolbar = toolbar.child(
            Button::new("reload-submodules")
                .ghost()
                .label(message("repo_reload"))
                .disabled(running || loading)
                .on_click(cx.listener(|this, _, _, cx| this.reload_submodules(cx))),
        );
        if let Some(stop) = &submodules.stop {
            let stop = stop.clone();
            toolbar = toolbar.child(
                Button::new("stop-submodules")
                    .primary()
                    .label(message("submodule_stop"))
                    .track_focus(&submodules.stop_focus)
                    .disabled(stop.load(Ordering::Acquire))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        stop.store(true, Ordering::Release);
                        cx.notify();
                    })),
            );
        }
        panel = panel.child(heading("submodule-heading", "submodules"));
        if let Some(error) = &submodules.error {
            panel = panel.child(submodule_feedback(
                "submodules-error",
                Role::Alert,
                diagnostic(error).into(),
            ));
        } else if !loading && submodules.rows.is_empty() {
            panel = panel.child(submodule_feedback(
                "submodules-empty",
                Role::Status,
                message("submodule_empty"),
            ));
        }
        for (index, row) in submodules.rows.iter().enumerate() {
            let path = row.path.clone();
            let state = module_state(row);
            let address = module_address(row, SubmoduleAction::Update);
            let recorded = module_recorded(row);
            panel = panel.child(
                div()
                    .id(("submodule-row", index))
                    .role(Role::Group)
                    .aria_label(format!(
                        "{}\n{address}\n{recorded}\n{state}",
                        path.display()
                    ))
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Checkbox::new(("select-submodule", index))
                            .min_h(px(32.))
                            .py_2()
                            .label(path.display().to_string())
                            .accessibility_label(
                                t!("submodule_select", path = path.display()).into_owned(),
                            )
                            .checked(submodules.selected.contains(&path))
                            .disabled(unavailable)
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                if *checked {
                                    this.submodules.selected.insert(path.clone());
                                } else {
                                    this.submodules.selected.remove(&path);
                                }
                                cx.notify();
                            })),
                    )
                    .child(Label::new(state).font_weight(FontWeight::MEDIUM))
                    .child(repository_detail("submodule-address", address, cx))
                    .child(repository_detail("submodule-recorded", recorded, cx)),
            );
        }
        for (index, (role, text)) in submodules.reports.iter().enumerate() {
            panel = panel.child(submodule_feedback(
                ("submodule-result", index),
                *role,
                text.clone(),
            ));
        }
        let progress = if let Some(stop) = &submodules.stop {
            let text = if stop.load(Ordering::Acquire) {
                message("submodule_stopping").to_string()
            } else {
                let total = submodules.selected.len();
                let current = (submodules.reports.len() + 1).min(total);
                t!("submodule_running", current = current, total = total).into_owned()
            };
            Some(progress_text(text, submodules.progress.as_ref()).into())
        } else {
            loading.then(|| message("git_loading"))
        };
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(scroll_repository_column(panel))
            .child(command_footer(toolbar, cx))
            .child(repository_column().child(panel_feedback(progress, None).px_4()))
    }

    fn reload_sparse(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone().filter(|_| !self.sparse.writing) else {
            return;
        };
        let view = &mut self.sparse;
        view.checking = false;
        let request = view.read.start();
        let cancel = request.clone();
        let task = cx
            .background_executor()
            .spawn(async move { SparseState::read(&tree, Mode::OfflineBackgroundRead(&cancel)) });
        cx.spawn(async move |this, cx| {
            let state = task.await;
            let _ = this.update(cx, |this, cx| {
                let view = &mut this.sparse;
                if view.read.finish(&request) {
                    let follow_actual = view
                        .state
                        .as_ref()
                        .is_none_or(|old| old.directories() == &view.selected);
                    view.set_state(state, follow_actual);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn review_sparse(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        let view = &mut self.sparse;
        if view.writing || view.read.pending() || view.load_error.is_some() {
            return;
        }
        let Some(state) = view.state.clone() else {
            return;
        };
        let change = match index {
            0 => SparseChange::Directories(view.selected.clone()),
            _ if state.can_disable() => SparseChange::Disable,
            _ => return,
        };
        view.reports.clear();
        view.checking = true;
        let request = view.read.start();
        let cancel = request.clone();
        let task = cx
            .background_executor()
            .spawn(async move { state.plan(change, Mode::OfflineBackgroundRead(&cancel)) });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, w, cx| {
                let view = &mut this.sparse;
                if !view.read.finish(&request) {
                    return;
                }
                view.checking = false;
                match result {
                    Ok(plan) if plan.blockers().is_empty() => {
                        this.confirm_sparse(index, plan, w, cx);
                    }
                    Ok(plan) => view.report_blockers(plan.blockers()),
                    Err(error) => {
                        view.reports.push((Role::Alert, sparse_write_error(error)));
                        this.reload_sparse(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_sparse(
        &self,
        index: usize,
        plan: SparsePlan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tree) = self.tree.clone() else {
            return;
        };
        let mut scope = tree.root_path.display().to_string();
        let action = match plan.change() {
            SparseChange::Directories(paths) => {
                scope.push_str(&format!("\n{}", message("sparse_root_ancestors")));
                for path in paths {
                    scope.push('\n');
                    scope.push_str(&path.display().to_string());
                }
                "sparse_apply"
            }
            SparseChange::Disable => "sparse_disable",
        };
        if plan.migrates_config() {
            scope.push_str(&format!("\n{}", message("sparse_migration")));
        }
        if plan.replaces_custom_rules() {
            scope.push_str(&format!("\n{}", message("sparse_replace_custom")));
        }
        scope.push_str(&format!(
            "\n{}",
            t!(
                "sparse_affected",
                removed = plan.removed_count(),
                restored = plan.restored_count()
            )
        ));
        let owner = self.owner.clone();
        let view = cx.entity().downgrade();
        confirm_target(w, cx, message(action), scope.into(), move |w, cx| {
            let valid = owner.upgrade().is_some_and(|owner| {
                let workspace = owner.read(cx);
                workspace.page == Page::RepositoryActions
                    && workspace
                        .actions
                        .as_ref()
                        .is_some_and(|actions| actions.entity_id() == view.entity_id())
            });
            if valid {
                let _ = view.update(cx, |this, cx| this.run_sparse(tree, index, plan, w, cx));
            }
        });
    }

    fn run_sparse(
        &mut self,
        tree: Worktree,
        index: usize,
        plan: SparsePlan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = &mut self.sparse;
        if self.tree.as_ref() != Some(&tree)
            || self.action != Action::Sparse
            || view.writing
            || matches!(plan.change(), SparseChange::Directories(dirs) if dirs != &view.selected)
        {
            view.reports.push((Role::Alert, message("repo_stale")));
            cx.notify();
            return;
        }
        view.read.cancel();
        view.reports.clear();
        view.writing = true;
        let queue = self.refresh.clone();
        let task = cx
            .background_executor()
            .spawn(async move { plan.apply(true, &queue) });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, w, cx| {
                let view = &mut this.sparse;
                view.writing = false;
                let focus = match result {
                    Ok(outcome) => {
                        let success = outcome.result.is_ok();
                        match outcome.result {
                            Ok(()) => view.reports.push((Role::Status, message("sparse_saved"))),
                            Err(SparseFailure::Blocked(blockers)) => {
                                view.report_blockers(&blockers)
                            }
                            Err(error) => view.reports.push((Role::Alert, sparse_failure(error))),
                        }
                        view.set_state(outcome.state, success);
                        if success && index == 1 { 0 } else { index }
                    }
                    Err(error) => {
                        view.reports.push((Role::Alert, sparse_write_error(error)));
                        this.reload_sparse(cx);
                        index
                    }
                };
                if let Some(folder) = this
                    .owner
                    .upgrade()
                    .and_then(|owner| owner.read(cx).active_folder().cloned())
                {
                    folder.update(cx, |folder, cx| folder.refresh_sparse_files(&tree, w, cx));
                }
                let view = &this.sparse;
                if view.action_focus[index].is_focused(w) {
                    let target = if view.load_error.is_some() || view.read.pending() {
                        view.reload_focus.clone()
                    } else {
                        view.action_focus[focus].clone()
                    };
                    w.on_next_frame(move |w, cx| target.focus(w, cx));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_sparse(&self, mut panel: Stateful<Div>, cx: &mut Context<Self>) -> Div {
        let view = &self.sparse;
        let loading = view.read.pending();
        let unavailable = view.writing || loading || view.load_error.is_some();
        panel = panel.child(heading("sparse-heading", "sparse_checkout"));
        if let Some(state) = &view.state {
            let mode = message(match state.mode() {
                SparseMode::Disabled => "sparse_off",
                SparseMode::Cone => "sparse_cone",
                SparseMode::Custom => "sparse_custom",
            });
            panel = panel.child(submodule_feedback(
                "sparse-mode",
                Role::Status,
                t!("sparse_current", mode = mode, count = state.retained())
                    .into_owned()
                    .into(),
            ));
            if let Some(source) = state.config_source() {
                panel = panel.child(repository_detail(
                    "sparse-config-source",
                    t!("sparse_config_source", path = source.display()).into_owned(),
                    cx,
                ));
            }
            match state.mode() {
                SparseMode::Cone => {
                    let scope = state
                        .directories()
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !scope.is_empty() {
                        panel = panel.child(Label::new(
                            t!("sparse_current_dirs", dirs = scope).into_owned(),
                        ));
                    }
                }
                SparseMode::Custom => {
                    let rules = state
                        .rules()
                        .map(|rules| String::from_utf8_lossy(rules).into_owned())
                        .unwrap_or_else(|| message("sparse_missing_rules").to_string());
                    panel = panel.child(Label::new(
                        t!("sparse_current_rules", rules = rules).into_owned(),
                    ));
                }
                SparseMode::Disabled => {}
            }
        }
        let mut toolbar = Toolbar::new("sparse-actions")
            .aria_label(message("sparse_checkout"))
            .flex()
            .flex_wrap()
            .gap_2();
        for (index, key) in ["sparse_preview", "sparse_review_disable"]
            .into_iter()
            .enumerate()
        {
            let disabled = unavailable
                || view
                    .state
                    .as_ref()
                    .is_none_or(|state| index == 1 && !state.can_disable());
            toolbar = toolbar.child(
                Button::new(key)
                    .label(message(key))
                    .when(index == 0, |button| button.primary())
                    .track_focus(&view.action_focus[index])
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, _, w, cx| this.review_sparse(index, w, cx))),
            );
        }
        toolbar = toolbar.child(
            Button::new("reload-sparse")
                .ghost()
                .label(message("refresh"))
                .track_focus(&view.reload_focus)
                .disabled(view.writing || loading)
                .on_click(cx.listener(|this, _, _, cx| this.reload_sparse(cx))),
        );
        if let Some(error) = &view.load_error {
            panel = panel.child(submodule_feedback(
                "sparse-read-error",
                Role::Alert,
                error.clone().into(),
            ));
        }
        let feedback =
            div()
                .flex()
                .flex_col()
                .gap_2()
                .px_4()
                .children(
                    view.reports
                        .iter()
                        .enumerate()
                        .map(|(index, (role, text))| {
                            submodule_feedback(("sparse-result", index), *role, text.clone())
                        }),
                );
        let mut directories = Vec::new();
        if let Some(state) = &view.state {
            panel = panel.child(Label::new(message("sparse_root_ancestors")));
            let pages = state.choices().len().div_ceil(SPARSE_CHOICES_PER_PAGE);
            if pages > 1 {
                panel = panel.child(
                    Pagination::new("sparse-directory-pages")
                        .current_page(view.page)
                        .total_pages(pages)
                        .disabled(unavailable)
                        .on_click(cx.listener(|this, page: &usize, _, cx| {
                            this.sparse.page = *page;
                            cx.notify();
                        })),
                );
            }
            let start = (view.page - 1) * SPARSE_CHOICES_PER_PAGE;
            for (index, path) in state
                .choices()
                .iter()
                .enumerate()
                .skip(start)
                .take(SPARSE_CHOICES_PER_PAGE)
            {
                let checked = view.selected.contains(path);
                let path = path.clone();
                directories.push(
                    div()
                        .id(("sparse-directory-row", index))
                        .px_4()
                        .track_focus(&view.directory_focus[index - start])
                        .child(
                            Checkbox::new(("sparse-directory", index))
                                .min_h(px(32.))
                                .py_2()
                                .label(path.display().to_string())
                                .accessibility_label(
                                    t!("sparse_select", path = path.display()).into_owned(),
                                )
                                .checked(checked)
                                .disabled(unavailable)
                                .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                    if *checked {
                                        this.sparse.selected.insert(path.clone());
                                    } else {
                                        this.sparse.selected.remove(&path);
                                    }
                                    this.sparse.reports.clear();
                                    cx.notify();
                                })),
                        ),
                );
            }
        }
        let progress = if view.writing {
            Some(message("sparse_applying"))
        } else if view.checking {
            Some(message("sparse_checking"))
        } else {
            loading.then(|| message("git_loading"))
        };
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                repository_column()
                    .id("sparse-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&view.scroll)
                    .child(panel.flex_none())
                    .child(feedback)
                    .children(directories)
                    .vertical_scrollbar(&view.scroll),
            )
            .child(command_footer(toolbar, cx))
            .child(repository_column().child(panel_feedback(progress, None).px_4()))
    }
}

impl SparseView {
    fn set_state(&mut self, result: Result<SparseState, GitError>, follow_actual: bool) {
        match result {
            Ok(state) => {
                if follow_actual {
                    self.selected = state.directories().clone();
                }
                self.selected.retain(|path| state.choices().contains(path));
                self.page = self.page.min(
                    state
                        .choices()
                        .len()
                        .div_ceil(SPARSE_CHOICES_PER_PAGE)
                        .max(1),
                );
                self.state = Some(Arc::new(state));
                self.load_error = None;
            }
            Err(error) => {
                self.state = None;
                self.load_error = Some(diagnostic(&error));
            }
        }
    }

    fn report_blockers(&mut self, blockers: &[SparseBlocker]) {
        self.reports.push((Role::Alert, message("sparse_blocked")));
        self.reports.extend(blockers.iter().map(|blocker| {
            let reason = message(match blocker.kind {
                SparseBlockerKind::Directory => "sparse_bad_directory",
                SparseBlockerKind::Modified => "sparse_modified",
                SparseBlockerKind::Untracked => "sparse_untracked",
                SparseBlockerKind::Ignored => "sparse_ignored",
                SparseBlockerKind::Collision => "sparse_collision",
                SparseBlockerKind::Unmerged => "sparse_unmerged",
                SparseBlockerKind::Operation => "sparse_operation",
                SparseBlockerKind::Config => "sparse_config_blocked",
                SparseBlockerKind::Submodule => "sparse_submodule",
            });
            let detail = blocker.path().map_or(reason.clone(), |path| {
                format!("{reason} · {}", path.display()).into()
            });
            (Role::Alert, detail)
        }));
        self.scroll.scroll_to_item(1);
    }
}

fn sparse_failure(error: SparseFailure) -> SharedString {
    match error {
        SparseFailure::Confirmation => message("sparse_confirmation_required"),
        SparseFailure::Blocked(_) => message("sparse_blocked"),
        SparseFailure::Git(error) => diagnostic(&error).into(),
        SparseFailure::Unverified => message("sparse_unverified"),
        SparseFailure::SetCone(error) => {
            format!("{}\n{}", message("sparse_cone_failed"), diagnostic(&error)).into()
        }
    }
}

fn sparse_write_error(error: WriteError) -> SharedString {
    match error {
        WriteError::Stale => message("repo_stale"),
        WriteError::Git(error) => diagnostic(&error).into(),
    }
}

fn submodule_action_key(action: SubmoduleAction) -> &'static str {
    match action {
        SubmoduleAction::Init => "submodule_init",
        SubmoduleAction::Sync => "submodule_sync",
        SubmoduleAction::Update => "submodule_update",
    }
}

fn repository_column() -> Div {
    div().w_full().max_w(px(1160.)).mx_auto()
}

fn scroll_repository_column(content: Stateful<Div>) -> Div {
    repository_column()
        .flex_1()
        .min_h_0()
        .child(content.size_full().overflow_y_scrollbar())
}

fn command_footer(toolbar: Toolbar, cx: &App) -> Div {
    div()
        .flex_none()
        .border_t_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted)
        .child(repository_column().px_4().py_2().child(toolbar))
}

fn repository_detail(id: &'static str, text: String, cx: &App) -> Stateful<Div> {
    let text: SharedString = text.into();
    div()
        .id(id)
        .min_w_0()
        .child(
            Label::new(text.clone())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .truncate(),
        )
        .tooltip(move |w, cx| Tooltip::new(text.clone()).build(w, cx))
}

fn submodule_feedback(id: impl Into<ElementId>, role: Role, detail: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .role(role)
        .aria_label(detail.clone())
        .min_w_0()
        .child(Label::new(detail))
}

fn module_address(row: &Submodule, action: SubmoduleAction) -> String {
    let address = row
        .address(action)
        .unwrap_or_else(|| message("submodule_unavailable").to_string());
    t!("submodule_address", address = address).into_owned()
}

fn module_recorded(row: &Submodule) -> String {
    let recorded = if row.conflicted {
        message("submodule_conflict").to_string()
    } else {
        row.recorded
            .clone()
            .unwrap_or_else(|| message("submodule_unavailable").to_string())
    };
    t!("submodule_recorded", commit = recorded).into_owned()
}

fn module_state(row: &Submodule) -> String {
    let initialized = message(if row.initialized {
        "submodule_initialized"
    } else {
        "submodule_uninitialized"
    });
    let checkout = if let Some(head) = &row.head {
        let branch = row
            .branch
            .as_deref()
            .and_then(local_reference_name)
            .map(|branch| branch.to_string_lossy().into_owned())
            .unwrap_or_else(|| message("detached").to_string());
        t!("submodule_checkout", commit = head, branch = branch).into_owned()
    } else {
        message("submodule_no_checkout").to_string()
    };
    format!("{initialized} · {checkout}")
}

fn submodule_report(result: &SubmoduleResult, action: SubmoduleAction) -> (Role, SharedString) {
    let (role, label) = match &result.outcome {
        SubmoduleOutcome::Completed => (Role::Status, message("submodule_completed").to_string()),
        SubmoduleOutcome::Stopped => (Role::Status, message("submodule_stopped").to_string()),
        SubmoduleOutcome::Failed(error) => {
            let reason = match error {
                SubmoduleError::Stale => "repo_stale",
                SubmoduleError::Conflict => "submodule_conflict",
                SubmoduleError::MissingGitlink => "submodule_no_gitlink",
                SubmoduleError::MissingAddress => "submodule_no_address",
                SubmoduleError::NotInitialized => "submodule_init_required",
                SubmoduleError::UnsafePath => "submodule_path_unsafe",
                SubmoduleError::Dirty => "submodule_dirty",
                SubmoduleError::Unreferenced => "submodule_unreferenced",
                SubmoduleError::Busy => "submodule_busy",
                SubmoduleError::Unexpected => "submodule_unexpected",
                SubmoduleError::Git(error) => {
                    return (
                        Role::Alert,
                        submodule_details(result, action, &diagnostic(error)),
                    );
                }
            };
            (Role::Alert, message(reason).to_string())
        }
    };
    (role, submodule_details(result, action, &label))
}

fn submodule_details(
    result: &SubmoduleResult,
    action: SubmoduleAction,
    label: &str,
) -> SharedString {
    let mut detail = format!(
        "{} · {} · {label}",
        result.path.display(),
        message(submodule_action_key(action))
    );
    if let Some(row) = &result.actual {
        detail.push_str(&format!("\n{}", module_state(row)));
        if action != SubmoduleAction::Update {
            detail.push_str(&format!("\n{}", module_address(row, SubmoduleAction::Init)));
            if action == SubmoduleAction::Sync && row.head.is_some() {
                detail.push_str(&format!(
                    "\n{}",
                    module_address(row, SubmoduleAction::Update)
                ));
            }
        }
    }
    detail.into()
}

fn progress_text(status: String, progress: Option<&Progress>) -> String {
    let Some(progress) = progress else {
        return status;
    };
    let stage = message(match progress.stage {
        "Enumerating objects" => "repo_enumerating",
        "Counting objects" => "repo_counting",
        "Compressing objects" => "repo_compressing",
        "Writing objects" => "repo_writing",
        "Receiving objects" => "repo_receiving",
        "Resolving deltas" => "repo_resolving",
        "Updating files" => "repo_updating_files",
        "Checking out files" => "repo_checkout",
        "Filtering content" => "repo_filtering",
        "Checking connectivity" => "repo_connectivity",
        "Finding sources" => "repo_sources",
        _ => "repo_updating_refs",
    });
    match progress.percent {
        Some(pct) => format!("{status} {stage} {pct}%"),
        None => format!("{status} {stage}"),
    }
}

pub(super) fn diagnostic(error: &GitError) -> String {
    let mut detail = "";
    let key = match error {
        GitError::Exit { diagnostic, .. } => {
            detail = diagnostic;
            let text = diagnostic.to_ascii_lowercase();
            if [
                "authentication failed",
                "could not read username",
                "could not read password",
                "401",
                "terminal prompts disabled",
            ]
            .iter()
            .any(|s| text.contains(s))
            {
                "repo_auth_failed"
            } else if [
                "permission denied",
                "403",
                "denied to",
                "pre-receive hook declined",
            ]
            .iter()
            .any(|s| text.contains(s))
            {
                "repo_permission"
            } else if ["fast-forward", "fetch first", "divergent branches"]
                .iter()
                .any(|s| text.contains(s))
            {
                "repo_diverged"
            } else if text.contains("already exists") || text.contains("non-empty directory") {
                "repo_exists"
            } else if text.contains("overwritten")
                || text.contains("unmerged")
                || text.contains("not fully merged")
                || text.contains("used by worktree")
                || text.contains("already checked out")
            {
                "repo_protected"
            } else {
                "repo_git_failed"
            }
        }
        GitError::Io(e) => match e.kind() {
            io::ErrorKind::InvalidInput => match e.to_string().as_str() {
                "expected absolute destination" => "repo_need_destination",
                "invalid remote address" => "repo_need_address",
                "unknown remote" => "repo_unknown_remote",
                "unknown local branch" => "repo_unknown_branch",
                "unknown starting reference" => "repo_unknown_start",
                "detached HEAD" => "repo_detached",
                _ => "repo_invalid",
            },
            io::ErrorKind::AlreadyExists => "repo_exists",
            io::ErrorKind::PermissionDenied => "repo_permission",
            io::ErrorKind::NotFound => "git_missing",
            _ => "repo_git_failed",
        },
        GitError::UnsupportedVersion(_) => "git_missing",
        GitError::Cancelled => "repo_git_failed",
    };
    let mut result = message(key).to_string();
    if !detail.is_empty() {
        result.push('\n');
        result.push_str(detail);
    }
    result
}

impl Render for RepositoryActions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locked = self.running();
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(heading("repository-action-heading", "repository_actions"))
            .when_some(self.tree.clone(), |header, owner| {
                header.child(
                    Button::new("history-operations")
                        .label(message("git_operations"))
                        .disabled(locked)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(OpenOperations::new(owner.clone()))
                        })),
                )
            });
        let mut panel = div()
            .id("repository-action-page")
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .child(header);
        if let Some(tree) = &self.tree {
            panel = panel.child(repository_detail(
                "repository-action-worktree",
                format!("{} · {}", message("worktree"), tree.root_path.display()),
                cx,
            ));
            if tree.git_dir != tree.common_git_dir {
                panel = panel.child(repository_detail(
                    "repository-action-shared-repository",
                    format!(
                        "{} · {}",
                        message("repo_shared"),
                        tree.common_git_dir.display()
                    ),
                    cx,
                ));
            }
        }
        let mut choices = Toolbar::new("repository-action-choices")
            .aria_label(message("repository_actions"))
            .flex()
            .flex_wrap()
            .items_start()
            .gap_x_5()
            .gap_y_3()
            .pb_3()
            .border_b_1()
            .border_color(cx.theme().border);
        for (label, actions) in Action::GROUPS {
            if self.tree.is_none() && !actions[0].setup() {
                continue;
            }
            let mut buttons = div().flex().flex_wrap().gap_1();
            for &action in actions {
                buttons = buttons.child(
                    Button::new(action.key())
                        .label(message(action.key()))
                        .when(action == Action::Sparse, |button| {
                            button.track_focus(&self.sparse.entry_focus)
                        })
                        .selected(self.action == action)
                        .toggled(self.action == action)
                        .disabled(locked)
                        .on_click(cx.listener(move |this, _, w, cx| this.choose(action, w, cx))),
                );
            }
            choices = choices.child(
                ToolbarGroup::new(label)
                    .label(message(label))
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .min_w_0()
                    .max_w(relative(1.))
                    .child(Label::new(message(label)).font_weight(FontWeight::MEDIUM))
                    .child(buttons),
            );
        }
        panel = panel.child(choices);
        if self.action == Action::Submodules {
            return self.render_submodules(panel, cx);
        }
        if self.action == Action::Sparse {
            return self.render_sparse(panel, cx);
        }
        let confirming = matches!(self.status, Status::Confirm);
        for (index, (&key, field)) in self.action.fields().iter().zip(&self.fields).enumerate() {
            let address = matches!(key, "repo_source" | "repo_address");
            panel = panel.child(
                div()
                    .id(key)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_w(px(620.))
                    .child(
                        FormField::new()
                            .label_fn(move |_, _| Label::new(message(key)))
                            .child(
                                Input::new(&field.input)
                                    .disabled(locked || confirming)
                                    .aria_label(message(key))
                                    .when(address, |input| input.mask_toggle()),
                            ),
                    )
                    .when(address || key == "repo_destination", |row| {
                        row.child(
                            div().flex().child(
                                Button::new(("choose-path", index))
                                    .label(message("repo_choose_path"))
                                    .disabled(locked || confirming)
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        this.pick_path(index, !address, w, cx)
                                    })),
                            ),
                        )
                    })
                    .when(self.action == Action::Edit && address, |row| {
                        row.child(
                            div().flex().child(
                                Button::new("load-remote-address")
                                    .label(message("repo_load_address"))
                                    .disabled(locked)
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        let name = this.fields[0].value(cx);
                                        if let Some(address) =
                                            this.state.as_ref().and_then(|s| s.fetch_address(&name))
                                        {
                                            this.fields[1].set(address, w, cx);
                                        } else {
                                            this.status = Status::Failed(
                                                GitError::Io(io::Error::new(
                                                    io::ErrorKind::InvalidInput,
                                                    "unknown remote",
                                                ))
                                                .into(),
                                            );
                                        }
                                        cx.notify();
                                    })),
                            ),
                        )
                    }),
            );
        }
        if confirming && let Some(tree) = &self.tree {
            let key = match self.action {
                Action::Delete => "repo_confirm_delete",
                Action::Remove => "repo_confirm_remove",
                _ => "repo_confirm_pull",
            };
            let mut target = self.fields[0].value(cx);
            if self.action == Action::Pull {
                target.push("/");
                target.push(self.fields[1].value(cx));
            }
            let confirmation = t!(
                key,
                path = tree.root_path.display(),
                target = target.to_string_lossy()
            )
            .into_owned();
            panel = panel.child(
                div()
                    .id("review-repo-action")
                    .role(Role::Status)
                    .aria_label(confirmation.clone())
                    .child(confirmation),
            );
        }
        panel = panel.child(
            div().flex().child(
                Button::new("run-repo-action")
                    .primary()
                    .label(message(if confirming {
                        "repo_confirm"
                    } else {
                        "repo_apply"
                    }))
                    .disabled(
                        locked || self.loading || (!self.action.setup() && self.state.is_none()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !confirming
                            && matches!(this.action, Action::Delete | Action::Remove | Action::Pull)
                        {
                            this.status = Status::Confirm;
                            cx.notify();
                        } else {
                            this.submit(cx);
                        }
                    })),
            ),
        );
        if confirming {
            panel = panel.child(
                div().flex().child(
                    Button::new("cancel-repo-action")
                        .label(message("diff_cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.status = Status::Idle;
                            cx.notify();
                        })),
                ),
            );
        }
        let references = (!self.action.setup()).then(|| {
            // Reference snapshots can add, remove, or clear rows during a refresh.
            // Keep those changes inside a scroll area with a fixed footprint.
            let mut references = div()
                .id("action-scope-names")
                .h(px(128.))
                .flex_none()
                .flex()
                .flex_col();
            if let Some(state) = &self.state {
                let branch = state
                    .current
                    .branch
                    .as_deref()
                    .map(OsStr::to_string_lossy)
                    .map(|s| s.into_owned())
                    .unwrap_or_else(|| message("detached").to_string());
                references =
                    references.child(Label::new(format!("{} · {branch}", message("branch"))));
                if state.conflicts {
                    references = references.child(
                        div()
                            .id("repository-conflicts")
                            .role(Role::Alert)
                            .aria_label(message("repo_conflicts"))
                            .child(gpui_kit::component::alert::Alert::warning(
                                "conflicts-warning",
                                message("repo_conflicts"),
                            )),
                    );
                }
                let branches = matches!(
                    self.action,
                    Action::Create | Action::Switch | Action::Rename | Action::Delete
                );
                let names: Vec<_> = if branches {
                    state
                        .references()
                        .filter(|name| {
                            self.action == Action::Create || local_reference_name(name).is_some()
                        })
                        .collect()
                } else {
                    state.remotes().collect()
                };
                for (i, name) in names.into_iter().enumerate() {
                    let name = name.to_owned();
                    let shown = name.to_string_lossy().into_owned();
                    let local = local_reference_name(&name).is_some();
                    let current = state.current.branch.as_deref() == Some(name.as_os_str());
                    let target = name.clone();
                    let button = Button::new(("action-scope-name", i))
                        .small()
                        .ghost()
                        .label(shown.clone())
                        .disabled(locked)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.choose_reference_target(this.action, &target, w, cx);
                        }));
                    let view = cx.entity().downgrade();
                    references = references.child(attach(button, move |mut menu, _, _| {
                        let actions: &[_] = if branches {
                            if local {
                                &[
                                    Action::Switch,
                                    Action::Rename,
                                    Action::Delete,
                                    Action::Create,
                                ]
                            } else {
                                &[Action::Create]
                            }
                        } else {
                            &[
                                Action::Edit,
                                Action::Remove,
                                Action::Fetch,
                                Action::Pull,
                                Action::Push,
                            ]
                        };
                        for &action in actions {
                            let target = name.clone();
                            menu = menu.item(target_item(
                                message(action.key()),
                                !locked && !(action == Action::Delete && current),
                                view.clone(),
                                move |this, w, cx| {
                                    this.choose_reference_target(action, &target, w, cx)
                                },
                            ));
                        }
                        menu.item(copy_item(
                            message(if branches {
                                "menu_copy_ref"
                            } else {
                                "menu_copy_text"
                            }),
                            shown.clone(),
                        ))
                    }));
                }
            }
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    Button::new("reload-refs")
                        .label(message("repo_reload"))
                        .disabled(locked || self.loading)
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                )
                .child(references.overflow_y_scrollbar())
        });
        panel = panel.children(references);
        let mut result = match &self.status {
            Status::Idle | Status::Confirm => String::new(),
            Status::PickerFailed => message("picker_failed").to_string(),
            Status::Running(progress) => {
                let status = t!("repo_running", action = message(self.action.key())).into_owned();
                progress_text(status, progress.as_ref())
            }
            Status::Done => t!("repo_complete", action = message(self.action.key())).into_owned(),
            Status::Failed(error) => {
                let reason = match error {
                    WriteError::Stale => message("repo_stale").to_string(),
                    WriteError::Git(e) => diagnostic(e),
                };
                if self.scope.is_empty() {
                    format!("{}\n{reason}", message(self.action.key()))
                } else {
                    format!("{} · {}\n{reason}", message(self.action.key()), self.scope)
                }
            }
        };
        let progress = if locked {
            Some(std::mem::take(&mut result).into())
        } else {
            self.loading.then(|| message("git_loading"))
        };
        if let Some(e) = &self.load_error {
            if !result.is_empty() {
                result.push('\n');
            }
            result.push_str(&format!(
                "{}\n{}",
                message("repo_reload_failed"),
                diagnostic(e)
            ));
        }
        let notice = (!result.is_empty()).then(|| {
            let failure = matches!(self.status, Status::Failed(_) | Status::PickerFailed)
                || self.load_error.is_some();
            (
                if failure { Role::Alert } else { Role::Status },
                result.into(),
            )
        });
        let auth_failed = matches!(
            &self.status,
            Status::Failed(WriteError::Git(e))
                if credentials::is_auth_failure(e, None)
                    || matches!(self.action, Action::Fetch | Action::Pull | Action::Push | Action::Clone)
                        && matches!(e, GitError::Exit { diagnostic, .. } if diagnostic.to_ascii_lowercase().contains("permission denied"))
        );
        let footer = panel_feedback(progress, notice)
            .px_4()
            .when(auth_failed, |bar| {
                bar.right(
                    Button::new("repo-auth-credentials")
                        .small()
                        .outline()
                        .icon(assets::IconName::KeyRound)
                        .label(message("dashboard_batch_sign_in_item"))
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.open_credentials_for_action(w, cx);
                        })),
                )
            })
            .when_some(self.recover_path.clone(), |bar, path| {
                bar.right(
                    Button::new("open-created-tree")
                        .small()
                        .label(message("repo_open_existing"))
                        .on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(OpenDestination(path.clone()))),
                        ),
                )
            });
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(scroll_repository_column(panel))
            .child(repository_column().child(footer))
    }
}

impl RepositoryActions {
    fn open_credentials_for_action(&self, w: &mut Window, cx: &mut Context<Self>) {
        if self.action == Action::Clone {
            let source = self
                .fields
                .first()
                .map(|f| f.value(cx).to_string_lossy().into_owned())
                .unwrap_or_default();
            let prefill = CredentialTarget::parse(&source);
            let initial_tab = match prefill.as_ref().map(|t| t.transport) {
                Some(TransportKind::Ssh) => CredentialsTab::Ssh,
                _ => CredentialsTab::Https,
            };
            let workspace_roots = self
                .tree
                .as_ref()
                .map(|t| vec![t.root_path.clone()])
                .unwrap_or_default();
            open_credentials_dialog(
                CredentialsDialogOptions {
                    initial_tab,
                    cwd: self.tree.as_ref().map(|t| t.root_path.clone()),
                    workspace_roots,
                    prefill_target: prefill,
                    ..Default::default()
                },
                w,
                cx,
            );
            return;
        }
        let cwd = self.tree.as_ref().map(|t| t.root_path.clone());
        let remote = self
            .fields
            .first()
            .map(|f| f.value(cx))
            .filter(|v| !v.is_empty());
        let is_push = self.action == Action::Push;
        let lookup_cwd = cwd.clone();
        let task = cx.background_executor().spawn(async move {
            let (Some(dir), Some(remote)) = (lookup_cwd, remote) else {
                return None;
            };
            credentials::remote_target(&dir, &remote, is_push)
        });
        cx.spawn_in(w, async move |_, cx| {
            let prefill = task.await;
            let _ = cx.update(|w, cx| {
                let initial_tab = match prefill.as_ref().map(|t| t.transport) {
                    Some(TransportKind::Ssh) => CredentialsTab::Ssh,
                    _ => CredentialsTab::Https,
                };
                let workspace_roots = cwd.iter().cloned().collect();
                open_credentials_dialog(
                    CredentialsDialogOptions {
                        initial_tab,
                        cwd,
                        workspace_roots,
                        prefill_target: prefill,
                        ..Default::default()
                    },
                    w,
                    cx,
                );
            });
        })
        .detach();
    }
}

fn local_reference_name(name: &OsStr) -> Option<&OsStr> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes()
            .strip_prefix(b"refs/heads/")
            .map(OsStr::from_bytes)
    }
    #[cfg(not(unix))]
    {
        name.to_str()?.strip_prefix("refs/heads/").map(OsStr::new)
    }
}
