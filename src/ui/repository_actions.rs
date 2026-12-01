use super::{
    Page, Workspace,
    conflicts::OpenOperations,
    context_menu::{attach, copy_item, target_item},
    heading, message, panel_feedback,
};
use crate::git::{
    GitError, Progress,
    refs::{RefAction, RefState},
    repository::{RefreshQueue, Worktree, WriteError},
};
use gpui_kit::{
    base::Toolbar,
    component::{
        Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        form::Field as FormField,
        input::{Input, InputState},
        label::Label,
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};
use rust_i18n::t;
use std::{
    ffi::{OsStr, OsString},
    io,
    path::PathBuf,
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
}

impl Action {
    const ALL: [Self; 12] = [
        Self::Init,
        Self::Clone,
        Self::Create,
        Self::Switch,
        Self::Rename,
        Self::Delete,
        Self::Add,
        Self::Edit,
        Self::Remove,
        Self::Fetch,
        Self::Pull,
        Self::Push,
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
            Self::Init | Self::Clone => unreachable!("handled by repository creation"),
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
}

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
            .id("action-targets")
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .max_w(px(720.))
            .child(heading("action-target-heading", "switch_action_target"));
        if let Some(folder) = self.active_folder() {
            for (i, (tree, name)) in folder.read(cx).targets().enumerate() {
                let tree = tree.clone();
                let path = dunce::simplified(&tree.root_path).display().to_string();
                let click = tree.clone();
                let button = Button::new(("action-target", i))
                    .outline()
                    .label(name.to_owned())
                    .tooltip(path.clone())
                    .accessibility_label(path.clone())
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.activate_action_target(&click, w, cx);
                    }));
                let view = cx.entity().downgrade();
                list = list.child(attach(button, move |menu, _, _| {
                    let tree = tree.clone();
                    menu.item(target_item(
                        message("switch_action_target"),
                        true,
                        view.clone(),
                        move |this, w, cx| this.activate_action_target(&tree, w, cx),
                    ))
                    .item(copy_item(message("menu_copy_path"), path.clone()))
                }));
            }
        }
        list.overflow_y_scrollbar()
    }

    fn manage_tree(&mut self, tree: Option<Worktree>, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = &self.actions
            && form.read(cx).tree == tree
        {
            self.show(Page::RepositoryActions, w, cx);
            return;
        }
        let form = cx.new(|cx| RepositoryActions::new(tree, self.refresh.clone(), w, cx));
        cx.subscribe_in(&form, w, |this, _, event: &OpenDestination, w, cx| {
            this.show(Page::Workspace, w, cx);
            this.open(event.0.clone(), w, cx);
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
        };
        this.choose(action, w, cx);
        this.reload(cx);
        this
    }

    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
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
        self.picking || matches!(self.status, Status::Running(_))
    }

    fn choose(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        self.action = action;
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
        let mut panel = div()
            .id("repository-action-page")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .child(heading("repository-action-heading", "repository_actions"));
        if let Some(tree) = &self.tree {
            let owner = tree.clone();
            panel = panel.child(Label::new(format!(
                "{} · {}",
                message("worktree"),
                tree.root_path.display()
            )));
            panel = panel.child(
                div().flex().child(
                    Button::new("history-operations")
                        .label(message("git_operations"))
                        .disabled(locked)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(OpenOperations::new(owner.clone()))
                        })),
                ),
            );
            if tree.git_dir != tree.common_git_dir {
                panel = panel.child(Label::new(format!(
                    "{} · {}",
                    message("repo_shared"),
                    tree.common_git_dir.display()
                )));
            }
        }
        let mut choices = Toolbar::new("repository-action-choices")
            .aria_label(message("repository_actions"))
            .flex()
            .flex_wrap()
            .gap_2();
        for action in Action::ALL
            .into_iter()
            .filter(|a| a.setup() || self.tree.is_some())
        {
            choices = choices.child(
                Button::new(action.key())
                    .label(message(action.key()))
                    .selected(self.action == action)
                    .toggled(self.action == action)
                    .disabled(locked)
                    .on_click(cx.listener(move |this, _, w, cx| this.choose(action, w, cx))),
            );
        }
        panel = panel.child(choices);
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
                if let Some(progress) = progress {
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
                } else {
                    status
                }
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
        let footer = panel_feedback(progress, notice).px_4().when_some(
            self.recover_path.clone(),
            |bar, path| {
                bar.right(
                    Button::new("open-created-tree")
                        .small()
                        .label(message("repo_open_existing"))
                        .on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(OpenDestination(path.clone()))),
                        ),
                )
            },
        );
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(panel.overflow_y_scrollbar())
            .child(footer)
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
