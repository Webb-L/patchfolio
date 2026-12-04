mod changes;
mod conflicts;
mod context_menu;
mod credentials;
mod diff;
mod folder;
mod history;
mod icons;
mod organization;
mod project_window;
mod release_notifications;
mod repository_actions;
mod session;
mod theme;
mod workspace;

use crate::git::repository::RefreshQueue;
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Icon, IconName, Sizable, TitleBar, WindowExt,
        button::{Button, ButtonVariants},
        empty::Empty as EmptyState,
        group_box::GroupBox,
        h_flex,
        input::{Editor, EditorState},
        label::Label,
        menu::{DropdownMenu, PopupMenuItem},
        radio::{Radio, RadioGroup},
        scroll::ScrollableElement,
        spinner::Spinner,
        status_bar::StatusBar,
        tab::{Tab, TabBar},
        tooltip::Tooltip,
        window_paddings,
    },
    prelude::*,
    *,
};
use rust_i18n::t;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::git::repository::Worktree;
use crate::{
    git::GitError,
    storage::{AppSettings, Appearance, Language, RecentFolder, RecentFolders},
};
use project_window::RepositoryDestination;
use workspace::Entry;

actions!(patchfolio, [QuickOpenFiles, SearchWorkspaceFiles]);

fn message(key: &'static str) -> SharedString {
    t!(key).into_owned().into()
}

#[derive(Default)]
struct LatestGitRead(Option<Arc<AtomicBool>>);

impl LatestGitRead {
    fn start(&mut self) -> Arc<AtomicBool> {
        self.cancel();
        let request = Arc::<AtomicBool>::default();
        self.0 = Some(request.clone());
        request
    }

    fn pending(&self) -> bool {
        self.0.is_some()
    }

    fn finish(&mut self, request: &Arc<AtomicBool>) -> bool {
        if self
            .0
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, request))
        {
            self.0 = None;
            true
        } else {
            false
        }
    }

    fn cancel(&mut self) {
        if let Some(request) = self.0.take() {
            request.store(true, Ordering::Release);
        }
    }
}

impl Drop for LatestGitRead {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod git_read_tests {
    use super::LatestGitRead;
    use std::sync::atomic::Ordering;

    #[test]
    fn stale_git_reads_cannot_take_the_current_request() {
        let mut reads = LatestGitRead::default();
        let first = reads.start();
        let second = reads.start();
        assert!(first.load(Ordering::Acquire));
        assert!(!reads.finish(&first));
        assert!(reads.pending());
        assert!(reads.finish(&second));
        assert!(!reads.pending());
    }
}

fn panel_feedback(
    progress: Option<SharedString>,
    notice: Option<(Role, SharedString)>,
) -> StatusBar {
    let height = px(28.);
    // Reserve the same space even when there is no feedback.
    StatusBar::new()
        .flex_none()
        .h(height)
        .p_0()
        .border_0()
        .bg(transparent_black())
        .text_size(px(13.))
        .when_some(progress, |row, text| {
            row.child(
                h_flex()
                    .id("panel-progress")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .min_w_0()
                    .gap_1()
                    .child(div().flex_shrink_0().child(Spinner::new().small()))
                    .child(Label::new(text.clone()).min_w_0().truncate())
                    .tooltip(move |w, cx| Tooltip::new(text.clone()).build(w, cx)),
            )
        })
        .when_some(notice, |row, (role, text)| {
            row.child(
                div()
                    .id("panel-notice")
                    .role(role)
                    .aria_label(text.clone())
                    .flex_1()
                    .min_w_0()
                    .h(height)
                    .child(Label::new(text).line_height(height))
                    .overflow_y_scrollbar(),
            )
        })
}

fn notice_summary(text: SharedString) -> StatusBar {
    let summary = text.lines().next().unwrap_or_default().to_owned();
    panel_feedback(None, None).child(
        h_flex()
            .id("notice-summary")
            .role(Role::Alert)
            .aria_label(text)
            .h_full()
            .flex_1()
            .min_w_0()
            .items_center()
            .overflow_hidden()
            .child(Label::new(summary).min_w_0().truncate()),
    )
}

fn dismissible_notice(
    text: SharedString,
    dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> StatusBar {
    notice_summary(text.clone())
        .right(
            Button::new("notice-details")
                .label(message("notice_details"))
                .ghost()
                .small()
                .on_click(move |_, window, cx| {
                    let detail = cx.new(|cx| {
                        let mut editor = EditorState::new(window, cx).soft_wrap(true);
                        editor.set_value(text.as_str(), window, cx);
                        editor
                    });
                    window.open_dialog(cx, move |dialog, window, _| {
                        dialog
                            .title(message("notice_details"))
                            .centered()
                            .width(px(640.))
                            .child(
                                Editor::new(&detail)
                                    .h((window.viewport_size().height * 0.5).min(px(320.)))
                                    .readonly(true)
                                    .aria_label(message("notice_details")),
                            )
                    });
                }),
        )
        .right(
            Button::new("notice-dismiss")
                .ghost()
                .small()
                .icon(IconName::Close)
                .accessibility_label(message("notice_dismiss"))
                .tooltip(message("notice_dismiss"))
                .on_click(dismiss),
        )
}

fn heading(id: &'static str, key: &'static str) -> impl IntoElement {
    let label = message(key);
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(label.clone())
        .text_size(px(18.))
        .line_height(px(26.))
        .font_weight(FontWeight::MEDIUM)
        .child(label)
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Page {
    Workspace,
    ActionTarget,
    RepositoryActions,
    Organization,
    Operations,
    Settings,
    About,
}

enum Failure {
    Settings(&'static str, io::Error),
    RecentFolders(&'static str, io::Error),
    Picker(String),
    ProjectWindow(String),
    Open(PathBuf, GitError),
}

impl Failure {
    fn text(&self) -> String {
        match self {
            Self::Settings(key, error) | Self::RecentFolders(key, error) => {
                format!("{}\n{error}", message(key))
            }
            Self::Picker(detail) => format!("{}\n{detail}", message("picker_failed")),
            Self::ProjectWindow(detail) => {
                format!("{}\n{detail}", message("project_window_failed"))
            }
            Self::Open(path, error) => {
                let title = t!("open_failed", path = path.display());
                let detail = match error {
                    GitError::Io(e) if e.kind() == io::ErrorKind::NotFound => {
                        message("git_missing").to_string()
                    }
                    GitError::UnsupportedVersion(version) => {
                        let version = version
                            .map(|(a, b)| format!("{a}.{b}"))
                            .unwrap_or_else(|| message("unknown_version").to_string());
                        t!("git_old", version = version).into_owned()
                    }
                    GitError::Exit { diagnostic, .. }
                        if diagnostic.contains("this operation must be run in a work tree") =>
                    {
                        message("worktree_required").to_string()
                    }
                    GitError::Exit { diagnostic, .. }
                        if diagnostic.contains("dubious ownership") =>
                    {
                        message("ownership_error").to_string()
                    }
                    GitError::Exit { .. } => message("open_recovery").to_string(),
                    _ => error.to_string(),
                };
                format!("{title}\n{detail}")
            }
        }
    }
}

struct Workspace {
    actions: Option<Entity<repository_actions::RepositoryActions>>,
    actions_focus: FocusHandle,
    organization: Option<Entity<organization::Organization>>,
    organization_focus: FocusHandle,
    organizing_target: bool,
    operations: Option<Entity<conflicts::OperationsView>>,
    operations_back: Page,
    operations_focus: Option<FocusHandle>,
    created: Option<PathBuf>,
    refresh: RefreshQueue,
    batch_activity: Entity<folder::BatchActivity>,
    page: Page,
    settings: Entity<AppSettings>,
    session_save: Option<Task<()>>,
    saved_session: Option<(
        crate::storage::SessionProject,
        crate::storage::SessionLayout,
        bool,
    )>,
    missing_project: Option<PathBuf>,
    release_notice: Option<release_notifications::ReleaseNotice>,
    release_notice_focus: FocusHandle,
    recent_folders: Entity<RecentFolders>,
    busy: bool,
    picking: bool,
    folder: Option<Entity<folder::FolderView>>,
    workspace_open: bool,
    failure: Option<Failure>,
    open_focus: FocusHandle,
    credentials_focus: FocusHandle,
    settings_focus: FocusHandle,
    about_focus: FocusHandle,
    back_focus: FocusHandle,
}

impl Workspace {
    fn new(
        settings: Entity<AppSettings>,
        recent_folders: Entity<RecentFolders>,
        failure: Option<Failure>,
        target: Option<RecentFolder>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = settings.read(cx);
        let mut language = initial.language_preference;
        let mut theme = (initial.appearance, initial.theme_palette);
        theme::apply(theme.0, theme.1, window, cx);
        cx.observe_in(&settings, window, move |this, settings, w, cx| {
            let settings = settings.read(cx);
            let next_language = settings.language_preference;
            let next_theme = (settings.appearance, settings.theme_palette);
            if language != next_language {
                language = next_language;
                if let Some(folder) = &this.folder {
                    folder.update(cx, |folder, cx| folder.update_dashboard_language(w, cx));
                }
            }
            if theme != next_theme {
                theme = next_theme;
                theme::apply(theme.0, theme.1, w, cx);
            }
            cx.notify();
        })
        .detach();
        cx.observe(&recent_folders, |_, _, cx| cx.notify()).detach();
        cx.observe_window_appearance(window, |this, window, cx| {
            let settings = this.settings.read(cx);
            if settings.appearance == Appearance::System {
                theme::apply(Appearance::System, settings.theme_palette, window, cx);
            }
        })
        .detach();
        let workspace_window = window.window_handle().window_id();
        cx.observe_keystrokes(move |this, event, w, cx| {
            if w.window_handle().window_id() != workspace_window || event.action.is_some() {
                return;
            }
            let modifiers = event.keystroke.modifiers;
            let primary = if cfg!(target_os = "macos") {
                modifiers.platform && !modifiers.control
            } else {
                modifiers.control && !modifiers.platform
            };
            if !primary || modifiers.alt {
                return;
            }
            let key = &event.keystroke.key;
            if !modifiers.shift && key.eq_ignore_ascii_case("p") {
                this.open_file_search(false, w, cx);
            } else if modifiers.shift && key.eq_ignore_ascii_case("f") {
                this.open_file_search(true, w, cx);
            }
        })
        .detach();
        let (refresh, events) = RefreshQueue::channel();
        let (wake, listener) = async_channel::bounded(1);
        std::thread::spawn(move || {
            while events.recv().is_ok() {
                if wake.try_send(()).is_err() && wake.is_closed() {
                    break;
                }
            }
        });
        cx.spawn_in(window, async move |view, cx| {
            while listener.recv().await.is_ok() {
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
                while listener.try_recv().is_ok() {}
                if view
                    .update_in(cx, |this, w, cx| this.refresh_changed(w, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let open_focus = cx.focus_handle();
        window.focus(&open_focus, cx);
        if target.is_none() {
            Self::start_release_check(window, cx);
        }
        cx.spawn_in(window, async move |view, cx| {
            let _ = view.update_in(cx, |this, w, cx| {
                if let Some(target) = target {
                    this.open_recent_here(&target, w, cx);
                } else {
                    this.restore_last_session(w, cx);
                }
            });
        })
        .detach();
        Self {
            actions: None,
            actions_focus: cx.focus_handle(),
            organization: None,
            organization_focus: cx.focus_handle(),
            organizing_target: false,
            operations: None,
            operations_back: Page::Workspace,
            operations_focus: None,
            created: None,
            settings,
            session_save: None,
            saved_session: None,
            missing_project: None,
            release_notice: None,
            release_notice_focus: cx.focus_handle(),
            recent_folders,
            failure,
            refresh,
            batch_activity: cx.new(|_| folder::BatchActivity::default()),
            busy: false,
            picking: false,
            folder: None,
            workspace_open: false,
            page: Page::Workspace,
            open_focus,
            credentials_focus: cx.focus_handle(),
            settings_focus: cx.focus_handle(),
            about_focus: cx.focus_handle(),
            back_focus: cx.focus_handle(),
        }
    }

    pub(super) fn update_ssh_identity(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        let mut next = self.settings.read(cx).clone();
        next.ssh_identity = path.map(PathBuf::into_os_string);
        self.change_settings(next, cx);
    }

    fn open_credentials(&self, w: &mut Window, cx: &mut Context<Self>) {
        let mut workspace_roots = Vec::new();
        let mut seen_repos = std::collections::HashSet::new();
        let mut cwd = None;
        if let Some(folder) = self.active_folder() {
            let view = folder.read(cx);
            cwd = Some(view.root().to_path_buf());
            if let Some(active) = view.action_target()
                && seen_repos.insert(active.common_git_dir.clone())
            {
                workspace_roots.push(active.root_path);
            }
            for (tree, _) in view.targets() {
                if workspace_roots.len() >= 64 {
                    break;
                }
                if seen_repos.insert(tree.common_git_dir.clone()) {
                    workspace_roots.push(tree.root_path.clone());
                }
            }
        }
        credentials::open_credentials_dialog(
            credentials::CredentialsDialogOptions {
                cwd,
                workspace_roots,
                ..Default::default()
            },
            w,
            cx,
        );
    }

    fn apply_language(language: Language) {
        component::set_locale(language.resolve(sys_locale::get_locale().as_deref()));
    }

    fn change_settings(&mut self, next: AppSettings, cx: &mut Context<Self>) {
        match AppSettings::path().and_then(|path| next.save(&path)) {
            Ok(()) => {
                if next.language_preference != self.settings.read(cx).language_preference {
                    Self::apply_language(next.language_preference);
                }
                self.settings.update(cx, |settings, cx| {
                    *settings = next;
                    cx.notify();
                });
                if matches!(self.failure, Some(Failure::Settings(..))) {
                    self.failure = None;
                }
            }
            Err(error) => self.failure = Some(Failure::Settings("save_failed", error)),
        }
        cx.notify();
    }

    fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_busy(cx) {
            return;
        }
        if self.page == Page::RepositoryActions
            && page != Page::RepositoryActions
            && let Some(actions) = &self.actions
        {
            actions.update(cx, |form, _| form.cancel_workflow_reads());
        }
        if self.page == Page::Organization
            && page != Page::Organization
            && let Some(view) = &self.organization
        {
            view.update(cx, |view, cx| view.cancel_bundle_reads(cx));
        }
        let focus = match (self.page, page) {
            (Page::About, Page::Settings) => &self.about_focus,
            (
                _,
                Page::Settings
                | Page::About
                | Page::RepositoryActions
                | Page::ActionTarget
                | Page::Operations
                | Page::Organization,
            ) => &self.back_focus,
            (Page::RepositoryActions | Page::ActionTarget, _) => &self.actions_focus,
            (Page::Organization, _) => &self.organization_focus,
            (Page::Settings, _) => &self.settings_focus,
            _ => &self.open_focus,
        };
        window.focus(focus, cx);
        self.page = page;
        cx.notify();
    }

    fn page_busy(&self, cx: &App) -> bool {
        match self.page {
            Page::RepositoryActions => self.actions.as_ref().is_some_and(|a| a.read(cx).running()),
            Page::Organization => self
                .organization
                .as_ref()
                .is_some_and(|v| v.read(cx).running()),
            Page::Operations => self
                .operations
                .as_ref()
                .is_some_and(|v| v.read(cx).running()),
            _ => false,
        }
    }

    fn back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.page_busy(cx) {
            return;
        }
        if self.page == Page::Workspace {
            if self.busy || !self.workspace_open {
                return;
            }
            if self.guard_folder_navigation(w, cx, |this, w, cx| this.back(w, cx)) {
                return;
            }
            self.workspace_open = false;
            self.created = None;
            self.queue_session_save(cx);
        }
        match self.page {
            Page::Operations => {
                self.show(self.operations_back, w, cx);
                if self.page == Page::RepositoryActions
                    && let Some(actions) = &self.actions
                {
                    actions.update(cx, |form, cx| {
                        form.reload(cx);
                        form.reload_workflow(cx);
                    });
                }
                if let Some(focus) = self.operations_focus.take() {
                    w.focus(&focus, cx);
                }
            }
            Page::About => self.show(Page::Settings, w, cx),
            _ => self.show(Page::Workspace, w, cx),
        }
    }

    fn active_folder(&self) -> Option<&Entity<folder::FolderView>> {
        self.folder.as_ref().filter(|_| self.workspace_open)
    }

    fn open_file_search(&mut self, contents: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Workspace
            && !self.busy
            && !w.has_active_dialog(cx)
            && !context_menu::is_open(w, cx)
            && let Some(folder) = self.active_folder().cloned()
        {
            folder.update(cx, |folder, cx| folder.scoped_file_search(contents, w, cx));
        }
    }

    fn guard_folder_navigation(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
        after: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> bool {
        let Some(folder) = self.folder.clone() else {
            return false;
        };
        let view = folder.read(cx);
        if !view.files_need_confirmation(cx) && !view.file_navigation_busy() {
            return false;
        }
        let workspace = cx.weak_entity();
        folder.update(cx, |view, cx| {
            view.guard_files(w, cx, move |_, w, cx| {
                w.defer(cx, move |w, cx| {
                    let _ = workspace.update(cx, |workspace, cx| after(workspace, w, cx));
                });
            })
        })
    }

    fn choose(&mut self, search: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(message(if search { "find_repos" } else { "open" })),
        });
        self.busy = true;
        self.picking = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = prompt
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result.map_err(|e| e.to_string()));
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.picking = false;
                match result {
                    Ok(Some(paths)) if search && !paths.is_empty() => this.open_recent(
                        &RecentFolder::Workspace(paths[0].clone().into()),
                        window,
                        cx,
                    ),
                    Ok(Some(paths)) if !paths.is_empty() => {
                        this.open(paths[0].clone(), RepositoryDestination::Add, window, cx)
                    }
                    Err(error) => this.failure = Some(Failure::Picker(error)),
                    _ => (),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn remember_folder(&mut self, folder: RecentFolder, cx: &mut Context<Self>) {
        if let Err(error) = self.recent_folders.update(cx, |recent, cx| {
            if recent.remember(folder) {
                cx.notify();
                RecentFolders::path().and_then(|path| recent.save(&path))?;
            }
            Ok::<_, io::Error>(())
        }) {
            self.failure = Some(Failure::RecentFolders("recent_folders_save_failed", error));
        }
    }

    fn open_recent_here(&mut self, folder: &RecentFolder, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self
            .settings
            .read(cx)
            .session
            .projects
            .iter()
            .find(|project| {
                Path::new(&project.path) == folder.path()
                    && project.recursive == matches!(folder, RecentFolder::Workspace(_))
            })
            .cloned()
        {
            self.restore_project(project, w, cx);
            return;
        }
        match folder {
            RecentFolder::Repository(path) => {
                self.open(path.into(), RepositoryDestination::Replace, w, cx);
            }
            RecentFolder::Workspace(path) => self.search_folder(path.into(), w, cx),
        }
    }

    fn forget_recent(&mut self, project: &Path, w: &mut Window, cx: &mut Context<Self>) {
        match self.recent_folders.update(cx, |recent, cx| {
            RecentFolders::path().and_then(|path| recent.forget(project, &path))?;
            cx.notify();
            Ok::<_, io::Error>(())
        }) {
            Ok(()) => {
                if !self.workspace_open
                    && self
                        .folder
                        .as_ref()
                        .is_some_and(|folder| folder.read(cx).root() == project)
                {
                    self.folder = None;
                }
                let mut next = self.settings.read(cx).clone();
                next.session
                    .projects
                    .retain(|item| Path::new(&item.path) != project);
                if next
                    .session
                    .active_project
                    .as_deref()
                    .is_some_and(|path| Path::new(path) == project)
                {
                    next.session.active_project = None;
                }
                if next.session != self.settings.read(cx).session {
                    self.change_settings(next, cx);
                }
                if matches!(
                    self.failure,
                    Some(Failure::RecentFolders("recent_folders_save_failed", _))
                ) {
                    self.failure = None;
                }
                w.focus(&self.open_focus, cx);
            }
            Err(error) => {
                self.failure = Some(Failure::RecentFolders("recent_folders_save_failed", error));
            }
        }
        cx.notify();
    }

    fn open(
        &mut self,
        path: PathBuf,
        destination: RepositoryDestination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if self.guard_folder_navigation(window, cx, {
            let path = path.clone();
            move |this, w, cx| this.open(path, destination, w, cx)
        }) {
            return;
        }
        self.busy = true;
        self.created = None;
        self.failure = None;
        let task = cx.background_executor().spawn(async move {
            let repository = Worktree::discover(&path).and_then(|tree| {
                let entries = tree.worktrees()?;
                let current = entries
                    .iter()
                    .find(|w| w.path == tree.root_path)
                    .ok_or_else(|| io::Error::other("Worktree disappeared during discovery"))?;
                let recovery = tree.operation().is_ok_and(|operation| operation.is_some());
                let entry = if current.head.is_some() && !recovery {
                    Entry::History
                } else {
                    Entry::Changes
                };
                Ok((tree, entry, recovery))
            });
            (path, repository)
        });
        cx.spawn_in(window, async move |view, cx| {
            let (path, result) = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.busy = false;
                match result {
                    Ok((tree, entry, recovery)) => {
                        if this.open_in_workspace(tree.clone(), entry, destination, w, cx)
                            && recovery
                        {
                            this.open_operations(&conflicts::OpenOperations::new(tree), w, cx);
                        }
                    }
                    Err(GitError::Exit { ref diagnostic, .. })
                        if diagnostic
                            .lines()
                            .any(|line| line.starts_with("fatal: not a git repository")) =>
                    {
                        this.search_folder(path, w, cx);
                    }
                    Err(error) => this.failure = Some(Failure::Open(path, error)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh_changed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let batch = self.refresh.drain();
        if self.page == Page::RepositoryActions
            && let Some(view) = &self.actions
        {
            view.update(cx, |view, cx| view.refresh_workflows(&batch, cx));
        }
        if self.page == Page::Organization
            && let Some(view) = &self.organization
        {
            view.update(cx, |view, cx| view.refresh(&batch, cx));
        }
        if let Some(folder) = &self.folder
            && (!batch.worktrees.is_empty() || !batch.repositories.is_empty())
        {
            folder.update(cx, |view, cx| view.refresh_changed(&batch, cx));
        }
        if self.page == Page::Operations
            && let Some(view) = &self.operations
            && view.read(cx).affected_by(&batch)
        {
            view.update(cx, |view, cx| view.reload(w, cx));
        }
    }

    fn open_button(&self, primary: bool, compact: bool, cx: &Context<Self>) -> Button {
        let loading = self.busy && !self.picking;
        let label = message(if loading { "opening" } else { "open" });
        let button = Button::new("open")
            .icon(IconName::FolderOpen)
            .loading(loading)
            .when(!compact, |button| button.label(message("open")))
            .when(compact, |button| button.tooltip(label.clone()))
            .accessibility_label(label)
            .track_focus(&self.open_focus)
            .disabled(self.busy)
            .on_click(cx.listener(|this, _, window, cx| this.choose(false, window, cx)));
        if primary {
            button.primary()
        } else {
            button.ghost()
        }
    }

    fn search_button(&self, cx: &Context<Self>) -> Button {
        Button::new("find-repositories")
            .ghost()
            .icon(IconName::Search)
            .label(message("find_repos"))
            .disabled(self.busy)
            .on_click(cx.listener(|this, _, w, cx| this.choose(true, w, cx)))
    }

    fn folder_switcher(
        &self,
        current: Option<&Path>,
        compact: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let name = current.map_or_else(
            || "Patchfolio".into(),
            |path| {
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
            },
        );
        let title = current.map_or_else(
            || message("recent_folders"),
            |_| t!("switch_folder", folder = &name).into_owned().into(),
        );
        let tooltip =
            current.map_or_else(|| title.clone(), |path| path.display().to_string().into());
        let workspace = cx.entity().downgrade();
        Button::new("recent-folders")
            .ghost()
            .flex_shrink(1.)
            .min_w_0()
            .disabled(self.busy)
            // The popover handles the press, including clicks sent by assistive technology.
            .on_click(|_, _, _| {})
            .accessibility_label(title)
            .tooltip(tooltip)
            .when(compact, |button| button.icon(IconName::Folder))
            .when(!compact, |button| {
                button.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .max_w(px(200.))
                        .child(div().min_w_0().truncate().child(name.into_owned()))
                        .child(Icon::new(IconName::ChevronDown).xsmall().flex_shrink_0()),
                )
            })
            .dropdown_menu(move |mut menu, window, cx| {
                let Some(view) = workspace.upgrade() else {
                    return menu;
                };
                let view = view.read(cx);
                let active = view
                    .active_folder()
                    .map(|folder| folder.read(cx).location());
                let width = (window.viewport_size().width - px(36.)).min(px(500.));
                menu = menu.label(message("recent_folders"));
                for folder in view.recent_folders.read(cx).iter() {
                    let selected = active.as_ref() == Some(folder);
                    let label = dunce::simplified(folder.path()).display().to_string();
                    let folder = folder.clone();
                    let workspace = workspace.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .icon(Icon::new(IconName::Folder))
                            .checked(selected)
                            .on_click(move |_, w, cx| {
                                if !selected {
                                    let _ = workspace
                                        .update(cx, |this, cx| this.open_recent(&folder, w, cx));
                                }
                            }),
                    );
                }
                let change = workspace.clone();
                menu = menu.separator().item(
                    PopupMenuItem::new(message("find_repos"))
                        .icon(IconName::FolderOpen)
                        .on_click(move |_, w, cx| {
                            let _ = change.update(cx, |this, cx| this.choose(true, w, cx));
                        }),
                );
                menu.max_w(width).scrollable(true)
            })
    }

    fn bar(&self, width: Pixels, cx: &Context<Self>) -> impl IntoElement {
        let compact = width < px(1200.);
        let compact_actions = width < px(1600.);
        let gap = if width < px(520.) {
            px(0.)
        } else if compact {
            px(4.)
        } else {
            px(8.)
        };
        let mut bar = div()
            .id("toolbar")
            .role(Role::Toolbar)
            .w_full()
            .h_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(gap)
            .when(!cfg!(target_os = "linux"), |bar| {
                bar.px(if compact { px(8.) } else { px(12.) })
            })
            .when(cfg!(target_os = "windows"), |bar| {
                bar.on_mouse_down(MouseButton::Left, |_, window, cx| {
                    // Keep a press captured by a control out of the system title-bar drag loop.
                    if window.default_prevented() {
                        cx.stop_propagation();
                    }
                })
            });
        if self.page != Page::Workspace {
            let locked = self.page_busy(cx);
            return bar
                .child(
                    Button::new("back")
                        .ghost()
                        .disabled(locked)
                        .icon(IconName::ArrowLeft)
                        .label(message("back"))
                        .track_focus(&self.back_focus)
                        .on_click(cx.listener(|this, _, w, cx| this.back(w, cx))),
                )
                .when(
                    self.page == Page::RepositoryActions
                        && self
                            .active_folder()
                            .is_some_and(|f| f.read(cx).target_count() > 1),
                    |bar| {
                        bar.child(
                            Button::new("change-action-target")
                                .ghost()
                                .disabled(locked)
                                .icon(IconName::Folder)
                                .label(message("switch_action_target"))
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.show(Page::ActionTarget, w, cx)
                                })),
                        )
                    },
                );
        }
        if let Some(folder) = self.active_folder() {
            let view = folder.read(cx);
            bar = bar
                .child(
                    Button::new("back-to-projects")
                        .ghost()
                        .icon(IconName::ArrowLeft)
                        .accessibility_label(message("back_to_projects"))
                        .tooltip(message("back_to_projects"))
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, w, cx| this.back(w, cx))),
                )
                .child(self.folder_switcher(Some(view.root()), compact, cx));
            let pages = [
                None,
                Some(Entry::Files),
                Some(Entry::Changes),
                Some(Entry::History),
            ];
            let current = (!view.dashboard).then_some(view.entry);
            bar = bar.child(
                TabBar::new("workspace-navigation")
                    .outline()
                    .small()
                    .flex_none()
                    .selected_index(pages.iter().position(|page| *page == current).unwrap_or(0))
                    .children(pages.map(|page| {
                        let owner = folder.clone();
                        let label = message(page.map_or("dashboard", Entry::key));
                        let icon = match page {
                            None => Icon::new(assets::IconName::LayoutDashboard),
                            Some(Entry::Files) => Icon::new(IconName::Folder),
                            Some(Entry::Changes) => Icon::new(assets::IconName::Files),
                            Some(Entry::History) => {
                                Icon::new(assets::IconName::GitCommitHorizontal)
                            }
                        };
                        let tab = Tab::new()
                            .min_w(px(32.))
                            .min_h(px(32.))
                            .aria_label(label.clone())
                            .on_click(move |_, w, cx| {
                                owner.update(cx, |view, cx| match page {
                                    Some(entry) => view.switch(entry, w, cx),
                                    None => view.show_dashboard(cx),
                                });
                            });
                        if compact {
                            tab.icon(icon)
                                .tooltip(move |w, cx| Tooltip::new(label.clone()).build(w, cx))
                        } else {
                            tab.child(h_flex().gap_2().child(icon.small()).child(label))
                        }
                    })),
            );
            let owner = folder.clone();
            bar = bar
                .child(div().flex_1())
                .when(!view.dashboard, |bar| {
                    bar.child(view.scope_button(compact, folder, cx))
                })
                .child(self.open_button(false, compact_actions, cx))
                .child(
                    Button::new("organize")
                        .ghost()
                        .icon(assets::IconName::Files)
                        .when(!compact_actions, |b| b.label(message("organize")))
                        .tooltip(message("organize"))
                        .accessibility_label(message("organize"))
                        .track_focus(&self.organization_focus)
                        .disabled(self.busy || view.target_count() == 0)
                        .on_click(cx.listener(|this, _, w, cx| this.organize_repository(w, cx))),
                )
                .child(
                    Button::new("refresh")
                        .ghost()
                        .icon(IconName::RefreshCw)
                        .accessibility_label(message("refresh"))
                        .tooltip(message("refresh"))
                        .on_click(move |_, w, cx| {
                            owner.update(cx, |v, cx| v.refresh_workspace(w, cx))
                        }),
                );
        } else {
            bar = if self.recent_folders.read(cx).iter().next().is_some() {
                bar.child(self.folder_switcher(None, compact, cx))
            } else {
                bar.child(
                    h_flex()
                        .gap_2()
                        .child(img(icons::APP_ICON_PATH).size_4().flex_shrink_0())
                        .child(Label::new("Patchfolio").font_weight(FontWeight::MEDIUM)),
                )
            };
            bar = bar.child(div().flex_1());
        }
        let session_accounts = crate::git::credentials::session_account_count();
        let cred_label: SharedString = if session_accounts > 0 {
            format!("{} ({session_accounts})", message("credentials_title")).into()
        } else {
            message("credentials_title")
        };
        bar.child(
            Button::new("repository-actions")
                .ghost()
                .icon(gpui_kit::assets::IconName::GitBranch)
                .when(!compact_actions, |b| b.label(message("repository_actions")))
                .accessibility_label(message("repository_actions"))
                .tooltip(message("repository_actions"))
                .track_focus(&self.actions_focus)
                .disabled(self.busy)
                .on_click(cx.listener(|this, _, w, cx| this.manage_repository(w, cx))),
        )
        .child(
            Button::new("remote-credentials")
                .ghost()
                .icon(gpui_kit::assets::IconName::KeyRound)
                .when(!compact_actions, |b| b.label(cred_label.clone()))
                .accessibility_label(cred_label.clone())
                .tooltip(cred_label)
                .track_focus(&self.credentials_focus)
                .disabled(self.busy)
                .on_click(cx.listener(|this, _, w, cx| this.open_credentials(w, cx))),
        )
        .child(
            Button::new("settings")
                .ghost()
                .icon(IconName::Settings)
                .when(!compact_actions, |b| b.label(message("settings")))
                .accessibility_label(message("settings"))
                .tooltip(message("settings"))
                .track_focus(&self.settings_focus)
                .on_click(cx.listener(|this, _, w, cx| this.show(Page::Settings, w, cx))),
        )
    }

    fn settings_view(&self, short_window: bool, cx: &Context<Self>) -> impl IntoElement {
        let language_options = [
            ("system", Language::System),
            ("chinese", Language::Chinese),
            ("english", Language::English),
        ];
        let appearance_options = [
            ("system", Appearance::System),
            ("light", Appearance::Light),
            ("dark", Appearance::Dark),
        ];
        div()
            .id("settings-page")
            .flex_1()
            .min_h_0()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .when(short_window, |page| page.gap_2().py_2())
            .child(heading("settings-title", "settings"))
            .child(self.setting_menu(
                "language",
                language_options,
                cx,
                |settings| settings.language_preference,
                |settings, language| settings.language_preference = language,
                |radio, label, _| radio.label(label),
            ))
            .child(self.setting_menu(
                "project_window_setting",
                project_window::PROJECT_WINDOW_OPTIONS,
                cx,
                |settings| settings.project_window,
                |settings, window| settings.project_window = window,
                |radio, label, _| radio.label(label),
            ))
            .child(self.setting_menu(
                "appearance",
                appearance_options,
                cx,
                |settings| settings.appearance,
                |settings, appearance| settings.appearance = appearance,
                |radio, label, _| radio.label(label),
            ))
            .child(self.setting_menu(
                "theme_palette",
                theme::OPTIONS,
                cx,
                |settings| settings.theme_palette,
                |settings, palette| settings.theme_palette = palette,
                |radio, label, palette| {
                    radio.accessibility_label(label.clone()).child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Label::new(label))
                            .child(
                                div()
                                    .size(px(12.))
                                    .rounded_sm()
                                    .bg(theme::swatch(palette, cx.theme().mode.is_dark())),
                            ),
                    )
                },
            ))
            .child(self.credentials_setting_group(cx))
            .child(
                h_flex().child(
                    Button::new("open-about")
                        .outline()
                        .icon(IconName::Info)
                        .label(message("about_patchfolio"))
                        .track_focus(&self.about_focus)
                        .on_click(cx.listener(|this, _, w, cx| this.show(Page::About, w, cx))),
                ),
            )
            .overflow_y_scrollbar()
    }

    fn credentials_setting_group(&self, cx: &Context<Self>) -> impl IntoElement {
        let count = crate::git::credentials::session_account_count();
        let https_summary: SharedString = if count > 0 {
            t!("credentials_settings_summary_accounts", count = count)
                .into_owned()
                .into()
        } else {
            message("credentials_settings_summary_none")
        };
        let ssh_summary: SharedString = match crate::git::credentials::active_ssh_identity() {
            Some(path) => t!(
                "credentials_ssh_selected",
                path = dunce::simplified(&path).display()
            )
            .into_owned()
            .into(),
            None => message("credentials_ssh_system_default"),
        };
        let label = message("credentials_dialog_title");
        div()
            .id("settings-credentials")
            .role(Role::Group)
            .aria_label(label.clone())
            .child(
                GroupBox::new()
                    .gap_2()
                    .title(Label::new(label).font_weight(FontWeight::MEDIUM))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        Label::new(https_summary)
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .child(
                                        Label::new(ssh_summary)
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .whitespace_normal(),
                                    ),
                            )
                            .child(
                                h_flex().child(
                                    Button::new("settings-manage-credentials")
                                        .outline()
                                        .small()
                                        .icon(assets::IconName::KeyRound)
                                        .label(message("credentials_settings_manage"))
                                        .on_click(cx.listener(|this, _, w, cx| {
                                            this.open_credentials(w, cx);
                                        })),
                                ),
                            ),
                    ),
            )
    }

    fn about_view(&self, cx: &Context<Self>) -> impl IntoElement {
        let version = t!("about_version", version = env!("CARGO_PKG_VERSION")).into_owned();
        div()
            .id("about-page")
            .flex_1()
            .min_h_0()
            .p_4()
            .child(
                div()
                    .w_full()
                    .max_w(px(440.))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .child(img(icons::APP_ICON_PATH).size(px(40.)).flex_shrink_0())
                            .child(
                                div()
                                    .child(heading("about-title", "about_patchfolio"))
                                    .child(
                                        Label::new(version).text_color(cx.theme().muted_foreground),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .pt_3()
                            .gap_3()
                            .child(Label::new(message("about_license")))
                            .child(Label::new(env!("CARGO_PKG_LICENSE"))),
                    )
                    .when_some(
                        crate::release_notifications::releases_page(),
                        |page, url| {
                            page.child(
                                h_flex().child(
                                    Button::new("about-releases")
                                        .outline()
                                        .label(message("about_releases"))
                                        .on_click(move |_, _, cx| cx.open_url(url.as_str())),
                                ),
                            )
                        },
                    ),
            )
            .overflow_y_scrollbar()
    }

    fn recent_projects(&self, cx: &Context<Self>) -> impl IntoElement {
        let recent = self.recent_folders.read(cx);
        div()
            .flex()
            .flex_col()
            .w_full()
            .border_t_1()
            .border_color(cx.theme().border)
            .children(recent.iter().enumerate().map(|(i, folder)| {
                let project = folder.path().to_owned();
                let path = dunce::simplified(&project);
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned();
                let path = path.display().to_string();
                let icon = match folder {
                    RecentFolder::Workspace(_) => Icon::new(IconName::Folder),
                    RecentFolder::Repository(_) => Icon::new(assets::IconName::GitBranch),
                };
                let folder = folder.clone();
                let menu_folder = folder.clone();
                let menu_owner = cx.weak_entity();
                let menu_path = project.clone();
                let copy_path = path.clone();
                let remove = message("remove_recent_project");
                let project_label = format!("{name} · {path}");
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(context_menu::attach(
                        Button::new(("recent-project", i))
                            .ghost()
                            .flex_1()
                            .min_w_0()
                            .h(px(48.))
                            .px_2()
                            .disabled(self.busy)
                            .accessibility_label(project_label.clone())
                            .tooltip(path.clone())
                            .child(icon.small().flex_shrink_0())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_left()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(path),
                                    ),
                            )
                            .child(Icon::new(IconName::ArrowRight).small().flex_shrink_0())
                            .on_click(
                                cx.listener(move |this, _, w, cx| this.open_recent(&folder, w, cx)),
                            ),
                        move |menu, _, cx| {
                            let available = menu_owner.upgrade().is_some_and(|owner| {
                                let workspace = owner.read(cx);
                                !workspace.busy
                                    && workspace
                                        .recent_folders
                                        .read(cx)
                                        .iter()
                                        .any(|entry| entry.path() == menu_path)
                            });
                            let open = menu_folder.clone();
                            let remove = menu_path.clone();
                            menu.item(context_menu::target_item(
                                message("open"),
                                available,
                                menu_owner.clone(),
                                move |workspace, w, cx| {
                                    if workspace.busy
                                        || !workspace
                                            .recent_folders
                                            .read(cx)
                                            .iter()
                                            .any(|entry| entry.path() == open.path())
                                    {
                                        return false;
                                    }
                                    workspace.open_recent(&open, w, cx);
                                    true
                                },
                            ))
                            .item(context_menu::copy_item(
                                message("menu_copy_path"),
                                copy_path.clone(),
                            ))
                            .item(context_menu::target_item(
                                message("remove_recent_project"),
                                available,
                                menu_owner.clone(),
                                move |workspace, w, cx| {
                                    if workspace.busy
                                        || !workspace
                                            .recent_folders
                                            .read(cx)
                                            .iter()
                                            .any(|entry| entry.path() == remove)
                                    {
                                        return false;
                                    }
                                    workspace.forget_recent(&remove, w, cx);
                                    true
                                },
                            ))
                        },
                    ))
                    .child(
                        Button::new(("remove-recent-project", i))
                            .ghost()
                            .small()
                            .flex_none()
                            .icon(IconName::Close)
                            .disabled(self.busy)
                            .accessibility_label(format!("{remove} · {project_label}"))
                            .tooltip(remove)
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.forget_recent(&project, w, cx)
                            })),
                    )
            }))
    }

    fn work_area(&self, cx: &Context<Self>) -> AnyElement {
        if let Some(folder) = self.active_folder() {
            return folder.clone().into_any_element();
        }
        let has_projects = self.recent_folders.read(cx).iter().next().is_some();
        div()
            .id("welcome-page")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .p_4()
            .child(
                div()
                    .w_full()
                    .max_w(px(560.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .when(has_projects, |content| {
                        content
                            .mt_8()
                            .child(heading("recent-projects-title", "recent_projects"))
                    })
                    .when(!has_projects, |content| {
                        content.my_auto().child(
                            EmptyState::new()
                                .flex_none()
                                .items_stretch()
                                .text_left()
                                .gap_3()
                                .p_0()
                                .border_0()
                                .child(heading("welcome-title", "empty"))
                                .child(
                                    Label::new(message("choose"))
                                        .text_color(cx.theme().muted_foreground),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(self.open_button(true, false, cx))
                            .child(self.search_button(cx)),
                    )
                    .when(has_projects, |content| {
                        content.child(self.recent_projects(cx))
                    }),
            )
            .overflow_y_scrollbar()
            .into_any_element()
    }
    fn setting_menu<T: Copy + PartialEq + 'static, const N: usize>(
        &self,
        key: &'static str,
        options: [(&'static str, T); N],
        cx: &Context<Workspace>,
        selected: fn(&AppSettings) -> T,
        apply: fn(&mut AppSettings, T),
        decorate: impl Fn(Radio, SharedString, T) -> Radio,
    ) -> Stateful<Div> {
        let label = message(key);
        let current = selected(self.settings.read(cx));
        let controls =
            RadioGroup::horizontal("options")
                .selected_index(options.iter().position(|(_, value)| *value == current))
                .children(options.map(|(key, value)| {
                    decorate(Radio::new(key).min_h(px(32.)), message(key), value)
                }))
                .on_change(cx.listener(move |this, index: &usize, _, cx| {
                    if let Some((_, value)) = options.get(*index) {
                        let mut settings = this.settings.read(cx).clone();
                        apply(&mut settings, *value);
                        this.change_settings(settings, cx);
                    }
                }));
        let group = div()
            .id(key)
            .role(Role::Group)
            .aria_label(label.clone())
            .child(
                GroupBox::new()
                    .gap_2()
                    .title(Label::new(label).font_weight(FontWeight::MEDIUM))
                    .child(controls),
            );
        let owner = cx.weak_entity();
        context_menu::attach(group, move |mut menu, _, cx| {
            let Some(workspace) = owner.upgrade() else {
                return menu;
            };
            let current = selected(workspace.read(cx).settings.read(cx));
            for (label, value) in options {
                let owner = owner.clone();
                menu = menu.item(
                    PopupMenuItem::new(message(label))
                        .checked(value == current)
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                let mut settings = this.settings.read(cx).clone();
                                apply(&mut settings, value);
                                this.change_settings(settings, cx);
                            });
                        }),
                );
            }
            menu
        })
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let insets = window_paddings(window);
        let width = window.viewport_size().width - insets.left - insets.right;
        let feedback = if let Some(error) = self.failure.as_ref().map(Failure::text) {
            Some(dismissible_notice(
                error.into(),
                cx.listener(|this, _, _, cx| {
                    this.failure = None;
                    cx.notify();
                }),
            ))
        } else if let Some(recovery) = self.missing_project(cx) {
            Some(recovery)
        } else {
            self.created
                .as_ref()
                .filter(|_| self.page == Page::Workspace && !self.busy)
                .map(|path| {
                    let text = t!("repo_opened", path = path.display()).into_owned();
                    panel_feedback(None, Some((Role::Status, text.into())))
                })
        };
        let footer = match (self.page, feedback) {
            (Page::Workspace, None) if self.active_folder().is_some() => self
                .active_folder()
                .map(|folder| folder.update(cx, |view, cx| view.status(window, cx))),
            (Page::Workspace | Page::Settings | Page::About | Page::ActionTarget, feedback) => {
                Some(
                    feedback
                        .unwrap_or_else(|| panel_feedback(None, None))
                        .px_3()
                        .into_any_element(),
                )
            }
            (_, feedback) => feedback.map(|bar| bar.px_3().into_any_element()),
        };
        let release_notice = self.release_notice(cx);
        let footer = (footer.is_some() || release_notice.is_some()).then(|| {
            div()
                .mt_auto()
                .flex_none()
                .flex()
                .flex_col()
                .when(
                    matches!(
                        self.page,
                        Page::RepositoryActions | Page::Operations | Page::Organization
                    ),
                    |footer| {
                        footer
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .bg(cx.theme().background)
                    },
                )
                .children(release_notice)
                .children(footer)
        });
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .font_family(cx.theme().font_family.clone())
            .text_size(px(13.))
            .line_height(px(20.))
            .key_context("Patchfolio")
            .on_action(cx.listener(|this, _: &QuickOpenFiles, w, cx| {
                this.open_file_search(false, w, cx);
            }))
            .on_action(cx.listener(|this, _: &SearchWorkspaceFiles, w, cx| {
                this.open_file_search(true, w, cx);
            }))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, w, cx| {
                if w.has_active_dialog(cx) || context_menu::is_open(w, cx) {
                    return;
                }
                if e.keystroke.key == "escape" && this.page != Page::Workspace {
                    this.back(w, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                TitleBar::new()
                    .h(px(48.))
                    .bg(cx.theme().muted)
                    // Linux window controls sit outside the command row.
                    .when(cfg!(target_os = "linux"), |title_bar| title_bar.px_3())
                    .child(self.bar(width, cx)),
            )
            .child(match self.page {
                Page::RepositoryActions => self
                    .actions
                    .clone()
                    .expect("repository form")
                    .into_any_element(),
                Page::Settings => self
                    .settings_view(window.viewport_size().height < px(480.), cx)
                    .into_any_element(),
                Page::About => self.about_view(cx).into_any_element(),
                Page::Operations => self
                    .operations
                    .clone()
                    .expect("operations view")
                    .into_any_element(),
                Page::Organization => self
                    .organization
                    .clone()
                    .expect("organization view")
                    .into_any_element(),
                Page::ActionTarget => self.action_targets(cx).into_any_element(),
                Page::Workspace => self.work_area(cx),
            })
            .children(footer)
            .children(context_menu::overlay(window, cx))
    }
}

pub fn run() {
    application().with_assets(icons::AppIcons).run(|cx| {
        init(cx);
        let (quick_open, contents_search) = if cfg!(target_os = "macos") {
            ("cmd-p", "cmd-shift-f")
        } else {
            ("ctrl-p", "ctrl-shift-f")
        };
        cx.bind_keys([
            KeyBinding::new(quick_open, QuickOpenFiles, Some("Patchfolio")),
            KeyBinding::new(contents_search, SearchWorkspaceFiles, Some("Patchfolio")),
        ]);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let (settings, failure) =
            match AppSettings::path().and_then(|path| AppSettings::load(&path)) {
                Ok(settings) => (settings, None),
                Err(error) => (
                    AppSettings::default(),
                    Some(Failure::Settings("load_failed", error)),
                ),
            };
        let (recent, recent_failure) =
            match RecentFolders::path().and_then(|path| RecentFolders::load(&path)) {
                Ok(folders) => (folders, None),
                Err(error) => (
                    RecentFolders::default(),
                    Some(Failure::RecentFolders("recent_folders_load_failed", error)),
                ),
            };
        Workspace::apply_language(settings.language_preference);
        crate::git::credentials::set_ssh_identity(settings.ssh_identity.clone().map(PathBuf::from));
        let settings = cx.new(|_| settings);
        let recent = cx.new(|_| recent);
        let opened = project_window::open_workspace_window(
            cx,
            settings,
            recent,
            failure.or(recent_failure),
            None,
        );
        if let Err(error) = opened {
            eprintln!("Patchfolio: {error:#}");
            std::process::exit(1);
        }
        cx.activate(true);
    });
}
