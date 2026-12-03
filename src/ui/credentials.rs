use super::{
    Workspace, message,
    theme::{StatusTone, status_colors},
};
use crate::git::credentials::{
    self, CredentialHelperOption, CredentialTarget, SavedAccountSummary, SshAgentStatus,
    SshKeyInfo, StorageMode, TransportKind,
};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Icon, IconName, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        form::Field as FormField,
        h_flex,
        input::{Input, InputContentType, InputEvent, InputState},
        label::Label,
        radio::{Radio, RadioGroup},
        scroll::ScrollableElement,
        spinner::Spinner,
        tab::{Tab, TabBar},
        tag::Tag,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use rust_i18n::t;
use std::path::PathBuf;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CredentialsTab {
    #[default]
    Https,
    Ssh,
}

pub(super) type AuthCallback = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Default)]
pub(super) struct CredentialsDialogOptions {
    pub initial_tab: CredentialsTab,
    pub cwd: Option<PathBuf>,
    pub workspace_roots: Vec<PathBuf>,
    pub prefill_target: Option<CredentialTarget>,
    pub suggested_targets: Vec<CredentialTarget>,
    pub auto_retry_on_sign_in: bool,
    pub on_authenticated: Option<AuthCallback>,
}

struct WorkspaceCredentialSync(WeakEntity<Workspace>);

impl Global for WorkspaceCredentialSync {}

pub(super) fn register_workspace_sync(workspace: WeakEntity<Workspace>, cx: &mut App) {
    cx.set_global(WorkspaceCredentialSync(workspace));
}

fn notify_workspace_ssh_changed(path: Option<PathBuf>, w: &mut Window, cx: &mut App) {
    credentials::set_ssh_identity(path.clone());
    if let Some(sync) = cx.try_global::<WorkspaceCredentialSync>() {
        let workspace = sync.0.clone();
        let _ = workspace.update(cx, |this, cx| {
            this.update_ssh_identity(path, w, cx);
        });
    }
}

fn notify_workspace_credentials_changed(cx: &mut App) {
    if let Some(sync) = cx.try_global::<WorkspaceCredentialSync>() {
        let workspace = sync.0.clone();
        let _ = workspace.update(cx, |_, cx| {
            cx.notify();
        });
    }
}

pub(super) fn open_credentials_dialog(
    options: CredentialsDialogOptions,
    w: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| CredentialsDialog::new(options, w, cx));
    let focus_target = view.read(cx).initial_focus(cx);
    w.open_dialog(cx, move |dialog, window, _| {
        let closing = view.clone();
        let width = (window.viewport_size().width - px(32.))
            .max(px(320.))
            .min(px(620.));
        dialog
            .title(message("credentials_dialog_title"))
            .width(width)
            .close_button(false)
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| !closing.read(cx).busy())
            .child(view.clone())
    });
    w.on_next_frame(move |w, cx| w.focus(&focus_target, cx));
}

#[derive(Clone)]
struct Feedback {
    tone: StatusTone,
    text: SharedString,
}

struct EnvSnapshot {
    configured_helpers: Vec<String>,
    available_helpers: Vec<CredentialHelperOption>,
    discovered_http_targets: Vec<CredentialTarget>,
    ssh_keys: Vec<SshKeyInfo>,
    ssh_agent: SshAgentStatus,
    default_comment: String,
    default_username: Option<String>,
    auto_target: Option<CredentialTarget>,
}

pub(super) struct CredentialsDialog {
    tab: CredentialsTab,
    cwd: Option<PathBuf>,
    workspace_roots: Vec<PathBuf>,
    suggested_http_hosts: Vec<CredentialTarget>,
    auto_retry_on_sign_in: bool,
    on_authenticated: Option<AuthCallback>,

    host: Entity<InputState>,
    username: Entity<InputState>,
    secret: Entity<InputState>,
    host_edited: bool,
    username_edited: bool,
    storage: StorageMode,
    configured_helpers: Vec<String>,
    available_helpers: Vec<CredentialHelperOption>,
    selected_helper_index: usize,
    accounts: Vec<SavedAccountSummary>,

    ssh_keys: Vec<SshKeyInfo>,
    ssh_agent: SshAgentStatus,
    active_ssh: Option<PathBuf>,
    show_generate_ssh: bool,
    ssh_key_name: Entity<InputState>,
    ssh_key_comment: Entity<InputState>,

    loading_env: bool,
    saving: bool,
    generating_ssh: bool,
    feedback: Option<Feedback>,
    scroll: ScrollHandle,
    close_focus: FocusHandle,
}

impl CredentialsDialog {
    fn new(options: CredentialsDialogOptions, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let prefill_http = options
            .prefill_target
            .as_ref()
            .filter(|t| t.transport == TransportKind::Http)
            .cloned()
            .or_else(|| {
                options
                    .suggested_targets
                    .iter()
                    .find(|t| t.transport == TransportKind::Http)
                    .cloned()
            });
        let prefill_host = prefill_http
            .as_ref()
            .map(CredentialTarget::display_origin)
            .unwrap_or_default();
        let prefill_user = prefill_http
            .as_ref()
            .and_then(|t| t.username_hint.clone())
            .unwrap_or_default();
        let initial_target = prefill_http;

        let host = cx.new(|cx| {
            let mut input =
                InputState::new(w, cx).placeholder(message("credentials_host_placeholder"));
            if !prefill_host.is_empty() {
                input.set_value(prefill_host, w, cx);
            }
            input
        });
        let username = cx.new(|cx| {
            let mut input =
                InputState::new(w, cx).placeholder(message("credentials_username_placeholder"));
            if !prefill_user.is_empty() {
                input.set_value(prefill_user, w, cx);
            }
            input
        });
        let secret = cx.new(|cx| {
            InputState::new(w, cx)
                .masked(true)
                .placeholder(message("credentials_secret_placeholder"))
        });
        let ssh_key_name = cx.new(|cx| InputState::new(w, cx).placeholder("id_ed25519"));
        let ssh_key_comment = cx.new(|cx| InputState::new(w, cx).placeholder("you@example.com"));

        cx.subscribe_in(&host, w, |this, _, event: &InputEvent, w, cx| match event {
            InputEvent::Change => this.host_edited = true,
            InputEvent::PressEnter { .. } => this.submit_https(w, cx),
            _ => {}
        })
        .detach();
        cx.subscribe_in(
            &username,
            w,
            |this, _, event: &InputEvent, w, cx| match event {
                InputEvent::Change => this.username_edited = true,
                InputEvent::PressEnter { .. } => this.submit_https(w, cx),
                _ => {}
            },
        )
        .detach();
        cx.subscribe_in(&secret, w, |this, _, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_https(w, cx);
            }
        })
        .detach();
        for input in [&ssh_key_name, &ssh_key_comment] {
            cx.subscribe_in(input, w, |this, _, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.generate_ssh_key(w, cx);
                }
            })
            .detach();
        }

        let mut seen_hosts = std::collections::BTreeSet::new();
        let suggested_http_hosts = options
            .suggested_targets
            .into_iter()
            .filter(|t| t.transport == TransportKind::Http)
            .filter(|t| seen_hosts.insert(t.display_origin()))
            .collect();

        let effective_cwd = options.workspace_roots.first().cloned().or(options.cwd);

        let mut this = Self {
            tab: options.initial_tab,
            cwd: effective_cwd,
            workspace_roots: options.workspace_roots,
            suggested_http_hosts,
            auto_retry_on_sign_in: options.auto_retry_on_sign_in,
            on_authenticated: options.on_authenticated,
            host,
            username,
            secret,
            host_edited: false,
            username_edited: false,
            storage: StorageMode::GitHelper,
            configured_helpers: Vec::new(),
            available_helpers: Vec::new(),
            selected_helper_index: 0,
            accounts: credentials::list_session_accounts(),
            ssh_keys: Vec::new(),
            ssh_agent: SshAgentStatus::Unavailable,
            active_ssh: credentials::active_ssh_identity(),
            show_generate_ssh: false,
            ssh_key_name,
            ssh_key_comment,
            loading_env: true,
            saving: false,
            generating_ssh: false,
            feedback: None,
            scroll: ScrollHandle::new(),
            close_focus: cx.focus_handle(),
        };
        this.load_environment(initial_target, w, cx);
        this
    }

    fn busy(&self) -> bool {
        self.saving || self.generating_ssh
    }

    fn initial_focus(&self, cx: &App) -> FocusHandle {
        if self.tab == CredentialsTab::Ssh {
            return self.close_focus.clone();
        }
        if self.host.read(cx).value().trim().is_empty() {
            self.host.read(cx).focus_handle(cx)
        } else if self.username.read(cx).value().trim().is_empty() {
            self.username.read(cx).focus_handle(cx)
        } else {
            self.secret.read(cx).focus_handle(cx)
        }
    }

    fn load_environment(
        &mut self,
        initial_target: Option<CredentialTarget>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading_env = true;
        let cwd = self.cwd.clone();
        let roots = self.workspace_roots.clone();
        let task = cx.background_executor().spawn(async move {
            let configured_helpers = credentials::configured_credential_helpers(cwd.as_deref());
            let available_helpers = credentials::available_credential_helpers();
            let discovered_http_targets: Vec<CredentialTarget> =
                credentials::discover_remote_targets(&roots)
                    .into_iter()
                    .filter(|t| t.transport == TransportKind::Http)
                    .collect();
            let auto_target = initial_target.or_else(|| discovered_http_targets.first().cloned());
            let default_username = auto_target
                .as_ref()
                .and_then(|target| credentials::resolve_default_username(cwd.as_deref(), target))
                .or_else(|| credentials::default_git_username(cwd.as_deref()));
            let ssh_keys = credentials::discover_ssh_keys();
            let ssh_agent = credentials::ssh_agent_status();
            let default_comment = credentials::default_ssh_comment(cwd.as_deref());
            EnvSnapshot {
                configured_helpers,
                available_helpers,
                discovered_http_targets,
                ssh_keys,
                ssh_agent,
                default_comment,
                default_username,
                auto_target,
            }
        });
        cx.spawn_in(w, async move |view, cx| {
            let snapshot = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.loading_env = false;
                this.configured_helpers = snapshot.configured_helpers;
                this.available_helpers = snapshot.available_helpers;
                this.ssh_keys = snapshot.ssh_keys;
                this.ssh_agent = snapshot.ssh_agent;
                this.active_ssh = credentials::active_ssh_identity();
                this.accounts = credentials::list_session_accounts();

                let mut seen: std::collections::BTreeSet<String> = this
                    .suggested_http_hosts
                    .iter()
                    .map(CredentialTarget::display_origin)
                    .collect();
                for target in snapshot.discovered_http_targets {
                    if seen.insert(target.display_origin()) {
                        this.suggested_http_hosts.push(target);
                    }
                }

                if this.ssh_keys.is_empty() {
                    this.show_generate_ssh = true;
                }
                let default_name = if this.ssh_keys.iter().any(|k| k.name == "id_ed25519") {
                    "id_ed25519_patchfolio"
                } else {
                    "id_ed25519"
                };
                if this.ssh_key_name.read(cx).value().trim().is_empty() {
                    this.ssh_key_name
                        .update(cx, |input, cx| input.set_value(default_name, w, cx));
                }
                if this.ssh_key_comment.read(cx).value().trim().is_empty()
                    && !snapshot.default_comment.is_empty()
                {
                    this.ssh_key_comment.update(cx, |input, cx| {
                        input.set_value(snapshot.default_comment, w, cx)
                    });
                }

                let mut auto_filled = false;
                if !this.host_edited
                    && this.host.read(cx).value().trim().is_empty()
                    && let Some(target) = snapshot.auto_target
                {
                    let origin = target.display_origin();
                    this.host
                        .update(cx, |input, cx| input.set_value(origin, w, cx));
                    this.host_edited = false;
                    auto_filled = true;
                }
                if !this.username_edited
                    && this.username.read(cx).value().trim().is_empty()
                    && let Some(user) = snapshot.default_username
                {
                    this.username
                        .update(cx, |input, cx| input.set_value(user, w, cx));
                    this.username_edited = false;
                    auto_filled = true;
                }
                if auto_filled
                    && this.tab == CredentialsTab::Https
                    && this.host.read(cx).focus_handle(cx).is_focused(w)
                {
                    let next_focus = if this.username.read(cx).value().trim().is_empty() {
                        this.username.read(cx).focus_handle(cx)
                    } else {
                        this.secret.read(cx).focus_handle(cx)
                    };
                    w.focus(&next_focus, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn prefill_host_and_probe(
        &mut self,
        target: &CredentialTarget,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = target.display_origin();
        self.host
            .update(cx, |input, cx| input.set_value(origin, w, cx));
        self.host_edited = true;
        if let Some(hint) = &target.username_hint {
            self.username
                .update(cx, |input, cx| input.set_value(hint.clone(), w, cx));
        }
        let target_owned = target.clone();
        if let Some(key) = target.http_key()
            && let Some(existing) = self.accounts.iter().find(|a| a.key == key)
        {
            let user = existing.username.clone();
            self.username
                .update(cx, |input, cx| input.set_value(user, w, cx));
            let focus = self.secret.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
            cx.notify();
            return;
        }
        let cwd = self.cwd.clone();
        let probe = cx.background_executor().spawn(async move {
            credentials::resolve_default_username(cwd.as_deref(), &target_owned)
        });
        cx.spawn_in(w, async move |view, cx| {
            let user = probe.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if let Some(user) = user {
                    this.username
                        .update(cx, |input, cx| input.set_value(user, w, cx));
                    let focus = this.secret.read(cx).focus_handle(cx);
                    w.focus(&focus, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn submit_https(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let raw_host = self.host.read(cx).value().trim().to_owned();
        let username = self.username.read(cx).value().trim().to_owned();
        let secret = self.secret.read(cx).value().to_string();
        if raw_host.is_empty() || username.is_empty() || secret.is_empty() {
            self.feedback = Some(Feedback {
                tone: StatusTone::Danger,
                text: message("credentials_missing_fields"),
            });
            cx.notify();
            return;
        }
        let target = match CredentialTarget::parse_http_input(&raw_host) {
            Ok(target) => target,
            Err(_) => {
                self.feedback = Some(Feedback {
                    tone: StatusTone::Danger,
                    text: message("credentials_invalid_host"),
                });
                cx.notify();
                return;
            }
        };
        let Some(key) = target.http_key() else {
            self.feedback = Some(Feedback {
                tone: StatusTone::Danger,
                text: message("credentials_invalid_host"),
            });
            cx.notify();
            return;
        };
        let storage = self.storage;
        let configure_helper =
            if storage == StorageMode::GitHelper && self.configured_helpers.is_empty() {
                self.available_helpers
                    .get(self.selected_helper_index)
                    .map(|opt| opt.value)
            } else {
                None
            };
        let cwd = self.cwd.clone();
        self.saving = true;
        self.feedback = None;
        let task = cx.background_executor().spawn(async move {
            let result = credentials::sign_in_https(
                cwd.as_deref(),
                key,
                username,
                secret,
                storage,
                configure_helper,
            );
            let helpers = credentials::configured_credential_helpers(cwd.as_deref());
            (result, helpers)
        });
        cx.spawn_in(w, async move |view, cx| {
            let (result, helpers) = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.saving = false;
                this.configured_helpers = helpers;
                this.accounts = credentials::list_session_accounts();
                match result {
                    Ok(summary) => {
                        this.secret
                            .update(cx, |input, cx| input.set_value("", w, cx));
                        notify_workspace_credentials_changed(cx);
                        if this.auto_retry_on_sign_in
                            && let Some(callback) = this.on_authenticated.clone()
                        {
                            w.close_dialog(cx);
                            callback(w, cx);
                            return;
                        }
                        this.feedback = Some(Feedback {
                            tone: StatusTone::Success,
                            text: t!(
                                "credentials_saved",
                                origin = summary.key.display_origin(),
                                username = summary.username
                            )
                            .into_owned()
                            .into(),
                        });
                        if let Some(callback) = this.on_authenticated.clone() {
                            callback(w, cx);
                        }
                    }
                    Err(_) => {
                        this.feedback = Some(Feedback {
                            tone: StatusTone::Danger,
                            text: message("credentials_save_failed"),
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn sign_out_account(
        &mut self,
        account: SavedAccountSummary,
        erase_helper: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        self.saving = true;
        self.feedback = None;
        let cwd = self.cwd.clone();
        let origin = account.key.display_origin();
        let task = cx.background_executor().spawn(async move {
            credentials::sign_out_https(
                cwd.as_deref(),
                &account.key,
                Some(&account.username),
                erase_helper,
            )
        });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, _, cx| {
                this.saving = false;
                this.accounts = credentials::list_session_accounts();
                notify_workspace_credentials_changed(cx);
                this.feedback = Some(match result {
                    Ok(()) => Feedback {
                        tone: StatusTone::Success,
                        text: t!("credentials_signed_out", origin = origin)
                            .into_owned()
                            .into(),
                    },
                    Err(_) => Feedback {
                        tone: StatusTone::Danger,
                        text: message("credentials_save_failed"),
                    },
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn select_ssh_key(&mut self, path: Option<PathBuf>, w: &mut Window, cx: &mut Context<Self>) {
        self.active_ssh = path.clone();
        notify_workspace_ssh_changed(path, w, cx);
        if self.auto_retry_on_sign_in
            && self.active_ssh.is_some()
            && let Some(callback) = self.on_authenticated.clone()
        {
            w.close_dialog(cx);
            callback(w, cx);
            return;
        }
        cx.notify();
    }

    fn generate_ssh_key(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let name = self.ssh_key_name.read(cx).value().trim().to_owned();
        let comment = self.ssh_key_comment.read(cx).value().trim().to_owned();
        self.generating_ssh = true;
        self.feedback = None;
        let task = cx.background_executor().spawn(async move {
            let generated = credentials::generate_ed25519_ssh_key(&name, &comment);
            let keys = credentials::discover_ssh_keys();
            (generated, keys)
        });
        cx.spawn_in(w, async move |view, cx| {
            let (result, keys) = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.generating_ssh = false;
                this.ssh_keys = keys;
                match result {
                    Ok(info) => {
                        this.show_generate_ssh = false;
                        this.active_ssh = Some(info.private_path.clone());
                        notify_workspace_ssh_changed(Some(info.private_path), w, cx);
                        cx.write_to_clipboard(ClipboardItem::new_string(info.public_key));
                        this.feedback = Some(Feedback {
                            tone: StatusTone::Success,
                            text: t!("credentials_ssh_generated", name = info.name)
                                .into_owned()
                                .into(),
                        });
                    }
                    Err(error) => {
                        let key = match error.kind() {
                            std::io::ErrorKind::AlreadyExists => "credentials_ssh_exists",
                            std::io::ErrorKind::InvalidInput => "credentials_ssh_invalid_name",
                            _ => "credentials_ssh_generate_failed",
                        };
                        this.feedback = Some(Feedback {
                            tone: StatusTone::Danger,
                            text: message(key),
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_https_tab(&self, cx: &Context<Self>) -> Div {
        let dark = cx.theme().mode.is_dark();
        let muted = cx.theme().muted_foreground;
        let submit_label = if self.auto_retry_on_sign_in && self.on_authenticated.is_some() {
            message("credentials_sign_in_and_retry")
        } else {
            message("credentials_sign_in")
        };

        let storage_index = match self.storage {
            StorageMode::SessionOnly => 0,
            StorageMode::GitHelper => 1,
        };

        let mut content = div().flex().flex_col().gap_4();

        if self.auto_retry_on_sign_in && self.on_authenticated.is_some() {
            let (bg, fg, border) = status_colors(StatusTone::Warning, dark);
            content = content.child(
                h_flex()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .bg(bg)
                    .border_color(border)
                    .text_color(fg)
                    .text_xs()
                    .child(Icon::new(IconName::Info).xsmall().flex_shrink_0())
                    .child(Label::new(message("credentials_retry_note")).whitespace_normal()),
            );
        }

        if !self.suggested_http_hosts.is_empty() {
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        Label::new(message("credentials_detected_hosts"))
                            .text_xs()
                            .text_color(muted),
                    )
                    .child(
                        h_flex().flex_wrap().gap_1p5().children(
                            self.suggested_http_hosts
                                .iter()
                                .enumerate()
                                .map(|(i, target)| {
                                    let target_clone = target.clone();
                                    let label = target.display_origin();
                                    Button::new(("suggested-host", i))
                                        .xsmall()
                                        .outline()
                                        .icon(IconName::Globe)
                                        .label(label)
                                        .disabled(self.busy())
                                        .on_click(cx.listener(move |this, _, w, cx| {
                                            this.prefill_host_and_probe(&target_clone, w, cx);
                                        }))
                                }),
                        ),
                    ),
            );
        }

        // Sign-in form
        let mut form = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                FormField::new().label(message("credentials_host")).child(
                    Input::new(&self.host)
                        .small()
                        .content_type(InputContentType::Url)
                        .aria_label(message("credentials_host"))
                        .disabled(self.busy()),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        div().flex_1().min_w(px(200.)).child(
                            FormField::new()
                                .label(message("credentials_username"))
                                .child(
                                    Input::new(&self.username)
                                        .small()
                                        .content_type(InputContentType::Username)
                                        .aria_label(message("credentials_username"))
                                        .disabled(self.busy()),
                                ),
                        ),
                    )
                    .child(
                        div().flex_1().min_w(px(220.)).child(
                            FormField::new().label(message("credentials_secret")).child(
                                Input::new(&self.secret)
                                    .small()
                                    .mask_toggle()
                                    .content_type(InputContentType::Password)
                                    .aria_label(message("credentials_secret"))
                                    .disabled(self.busy()),
                            ),
                        ),
                    ),
            )
            .child(
                FormField::new()
                    .label(message("credentials_storage"))
                    .child(
                        RadioGroup::horizontal("credentials-storage")
                            .selected_index(Some(storage_index))
                            .disabled(self.busy())
                            .child(
                                Radio::new("storage-session")
                                    .min_h(px(28.))
                                    .label(message("credentials_storage_session")),
                            )
                            .child(
                                Radio::new("storage-helper")
                                    .min_h(px(28.))
                                    .label(message("credentials_storage_helper")),
                            )
                            .on_change(cx.listener(|this, index: &usize, _, cx| {
                                this.storage = if *index == 0 {
                                    StorageMode::SessionOnly
                                } else {
                                    StorageMode::GitHelper
                                };
                                cx.notify();
                            })),
                    ),
            );

        if self.storage == StorageMode::GitHelper {
            if self.loading_env {
                form = form.child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .text_color(muted)
                        .child(Spinner::new().xsmall())
                        .child(Label::new(message("loading"))),
                );
            } else if !self.configured_helpers.is_empty() {
                let helpers = self.configured_helpers.join(", ");
                form = form.child(
                    Label::new(t!("credentials_helper_detected", helpers = helpers).into_owned())
                        .text_xs()
                        .text_color(muted)
                        .whitespace_normal(),
                );
            } else if !self.available_helpers.is_empty() {
                form = form.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .p_2p5()
                        .rounded_md()
                        .bg(cx.theme().muted)
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            Label::new(message("credentials_helper_missing"))
                                .text_xs()
                                .text_color(muted)
                                .whitespace_normal(),
                        )
                        .child(
                            RadioGroup::vertical("credentials-helper-choice")
                                .selected_index(Some(
                                    self.selected_helper_index
                                        .min(self.available_helpers.len().saturating_sub(1)),
                                ))
                                .disabled(self.busy())
                                .children(self.available_helpers.iter().enumerate().map(
                                    |(i, opt)| {
                                        Radio::new(("helper-opt", i))
                                            .min_h(px(26.))
                                            .label(message(opt.label_key))
                                    },
                                ))
                                .on_change(cx.listener(|this, index: &usize, _, cx| {
                                    this.selected_helper_index = *index;
                                    cx.notify();
                                })),
                        ),
                );
            }
        }

        form = form.child(
            h_flex().justify_end().gap_2().child(
                Button::new("credentials-submit")
                    .primary()
                    .small()
                    .icon(assets::IconName::KeyRound)
                    .label(submit_label)
                    .loading(self.saving)
                    .disabled(self.busy())
                    .on_click(cx.listener(|this, _, w, cx| this.submit_https(w, cx))),
            ),
        );

        content = content.child(form);

        // Active signed-in accounts list
        let mut accounts_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                Label::new(message("credentials_active_accounts"))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM),
            );

        if self.accounts.is_empty() {
            accounts_section = accounts_section.child(
                Label::new(message("credentials_no_accounts"))
                    .text_xs()
                    .text_color(muted),
            );
        } else {
            let mut list = div()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(cx.theme().border);
            for (i, account) in self.accounts.iter().enumerate() {
                let origin = account.key.display_origin();
                let username = account.username.clone();
                let persisted = account.persisted;
                let edit_account = account.clone();
                let sign_out_account = account.clone();
                let erase_account = account.clone();
                let (badge_bg, badge_fg, badge_border) = if persisted {
                    status_colors(StatusTone::Success, dark)
                } else {
                    (cx.theme().muted, muted, cx.theme().border)
                };
                list = list.child(
                    h_flex()
                        .id(("session-account", i))
                        .justify_between()
                        .gap_2()
                        .py_2()
                        .px_1()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .id(("session-account-info", i))
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .flex_1()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_sm()
                                                .child(origin.clone()),
                                        )
                                        .child(
                                            Tag::custom(badge_bg, badge_fg, badge_border)
                                                .small()
                                                .child(message(if persisted {
                                                    "credentials_badge_helper"
                                                } else {
                                                    "credentials_badge_session"
                                                })),
                                        ),
                                )
                                .child(Label::new(username).text_xs().text_color(muted).truncate()),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .child(
                                    Button::new(("edit-account", i))
                                        .ghost()
                                        .xsmall()
                                        .label(message("credentials_edit"))
                                        .disabled(self.busy())
                                        .on_click(cx.listener(move |this, _, w, cx| {
                                            this.host.update(cx, |input, cx| {
                                                input.set_value(
                                                    edit_account.key.display_origin(),
                                                    w,
                                                    cx,
                                                );
                                            });
                                            this.username.update(cx, |input, cx| {
                                                input.set_value(
                                                    edit_account.username.clone(),
                                                    w,
                                                    cx,
                                                );
                                            });
                                            let focus = this.secret.read(cx).focus_handle(cx);
                                            w.focus(&focus, cx);
                                            cx.notify();
                                        })),
                                )
                                .when(persisted, |row| {
                                    row.child(
                                        Button::new(("erase-account", i))
                                            .ghost()
                                            .xsmall()
                                            .label(message("credentials_erase_helper"))
                                            .disabled(self.busy())
                                            .on_click(cx.listener(move |this, _, w, cx| {
                                                this.sign_out_account(
                                                    erase_account.clone(),
                                                    true,
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .child(
                                    Button::new(("sign-out-account", i))
                                        .ghost()
                                        .xsmall()
                                        .label(message("credentials_sign_out"))
                                        .disabled(self.busy())
                                        .on_click(cx.listener(move |this, _, w, cx| {
                                            this.sign_out_account(
                                                sign_out_account.clone(),
                                                false,
                                                w,
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                );
            }
            accounts_section = accounts_section.child(list);
        }

        content.child(accounts_section)
    }

    fn render_ssh_tab(&self, cx: &Context<Self>) -> Div {
        let dark = cx.theme().mode.is_dark();
        let muted = cx.theme().muted_foreground;

        let strategy_text: SharedString = match &self.active_ssh {
            Some(path) => t!(
                "credentials_ssh_selected",
                path = dunce::simplified(path).display()
            )
            .into_owned()
            .into(),
            None => message("credentials_ssh_system_default"),
        };

        let (agent_tag_bg, agent_tag_fg, agent_tag_border, agent_label) = match self.ssh_agent {
            SshAgentStatus::Available(count) => {
                let (bg, fg, border) = status_colors(StatusTone::Success, dark);
                (
                    bg,
                    fg,
                    border,
                    t!("credentials_ssh_agent_ready", count = count)
                        .into_owned()
                        .into(),
                )
            }
            SshAgentStatus::NoIdentities => {
                let (bg, fg, border) = status_colors(StatusTone::Warning, dark);
                (bg, fg, border, message("credentials_ssh_agent_empty"))
            }
            SshAgentStatus::Unavailable => (
                cx.theme().background,
                muted,
                cx.theme().border,
                message("credentials_ssh_agent_unavailable"),
            ),
        };

        let mut content = div().flex().flex_col().gap_4();

        // Strategy summary
        content = content.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(cx.theme().muted)
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    h_flex()
                        .justify_between()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Label::new(message("credentials_ssh_strategy"))
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM),
                        )
                        .child(
                            Tag::custom(agent_tag_bg, agent_tag_fg, agent_tag_border)
                                .small()
                                .child(agent_label),
                        ),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Label::new(strategy_text)
                                .text_xs()
                                .text_color(muted)
                                .whitespace_normal()
                                .flex_1(),
                        )
                        .when(self.active_ssh.is_some(), |row| {
                            row.child(
                                Button::new("ssh-use-default")
                                    .outline()
                                    .xsmall()
                                    .label(message("credentials_ssh_use_default"))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.select_ssh_key(None, w, cx);
                                    })),
                            )
                        }),
                ),
        );

        // Local SSH keys list
        let mut keys_section = div().flex().flex_col().gap_2().child(
            Label::new(message("credentials_ssh_keys_title"))
                .text_sm()
                .font_weight(FontWeight::MEDIUM),
        );

        if self.loading_env {
            keys_section = keys_section.child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(muted)
                    .child(Spinner::new().xsmall())
                    .child(Label::new(message("loading"))),
            );
        } else if self.ssh_keys.is_empty() {
            keys_section = keys_section.child(
                Label::new(message("credentials_ssh_no_keys"))
                    .text_xs()
                    .text_color(muted),
            );
        } else {
            let (active_bg, active_fg, active_border) = status_colors(StatusTone::Success, dark);
            let mut list = div()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(cx.theme().border);
            for (i, key) in self.ssh_keys.iter().enumerate() {
                let is_active = self.active_ssh.as_ref() == Some(&key.private_path);
                let select_path = key.private_path.clone();
                let pub_key = key.public_key.clone();
                let meta = if key.comment.is_empty() {
                    key.key_type.clone()
                } else {
                    format!("{} · {}", key.key_type, key.comment)
                };
                let full_path = dunce::simplified(&key.private_path).display().to_string();
                list = list.child(
                    h_flex()
                        .id(("ssh-key-row", i))
                        .justify_between()
                        .gap_2()
                        .py_2()
                        .px_1()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .id(("ssh-key-info", i))
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .flex_1()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_sm()
                                                .child(key.name.clone()),
                                        )
                                        .when(is_active, |row| {
                                            row.child(
                                                Tag::custom(active_bg, active_fg, active_border)
                                                    .small()
                                                    .child(message("credentials_ssh_in_use")),
                                            )
                                        }),
                                )
                                .child(Label::new(meta).text_xs().text_color(muted).truncate())
                                .tooltip(move |w, cx| Tooltip::new(full_path.clone()).build(w, cx)),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .child(
                                    Button::new(("ssh-copy-pub", i))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Copy)
                                        .label(message("credentials_ssh_copy_pub"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                pub_key.clone(),
                                            ));
                                            this.feedback = Some(Feedback {
                                                tone: StatusTone::Success,
                                                text: message("credentials_ssh_copied"),
                                            });
                                            cx.notify();
                                        })),
                                )
                                .when(!is_active, |row| {
                                    row.child(
                                        Button::new(("ssh-use-key", i))
                                            .outline()
                                            .xsmall()
                                            .label(message("credentials_ssh_use_key"))
                                            .on_click(cx.listener(move |this, _, w, cx| {
                                                this.select_ssh_key(
                                                    Some(select_path.clone()),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                }),
                        ),
                );
            }
            keys_section = keys_section.child(list);
        }
        content = content.child(keys_section);

        // Generate new Ed25519 SSH key section
        let mut gen_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex().child(
                    Button::new("ssh-toggle-generate")
                        .ghost()
                        .small()
                        .icon(if self.show_generate_ssh {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(message("credentials_ssh_generate_toggle"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_generate_ssh = !this.show_generate_ssh;
                            cx.notify();
                        })),
                ),
            );

        if self.show_generate_ssh {
            gen_section = gen_section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .p_3()
                    .rounded_md()
                    .bg(cx.theme().muted)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_3()
                            .child(
                                div().flex_1().min_w(px(180.)).child(
                                    FormField::new()
                                        .label(message("credentials_ssh_key_name"))
                                        .child(
                                            Input::new(&self.ssh_key_name)
                                                .small()
                                                .aria_label(message("credentials_ssh_key_name"))
                                                .disabled(self.busy()),
                                        ),
                                ),
                            )
                            .child(
                                div().flex_1().min_w(px(200.)).child(
                                    FormField::new()
                                        .label(message("credentials_ssh_key_comment"))
                                        .child(
                                            Input::new(&self.ssh_key_comment)
                                                .small()
                                                .content_type(InputContentType::EmailAddress)
                                                .aria_label(message("credentials_ssh_key_comment"))
                                                .disabled(self.busy()),
                                        ),
                                ),
                            ),
                    )
                    .child(
                        Label::new(message("credentials_ssh_key_hint"))
                            .text_xs()
                            .text_color(muted)
                            .whitespace_normal(),
                    )
                    .child(
                        h_flex().justify_end().child(
                            Button::new("ssh-generate-submit")
                                .primary()
                                .small()
                                .icon(IconName::Plus)
                                .label(message("credentials_ssh_generate"))
                                .loading(self.generating_ssh)
                                .disabled(self.busy())
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.generate_ssh_key(w, cx);
                                })),
                        ),
                    ),
            );
        }

        content.child(gen_section)
    }
}

impl Render for CredentialsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = cx.theme().mode.is_dark();
        let max_body_height = (window.viewport_size().height - px(210.))
            .max(px(220.))
            .min(px(520.));

        let selected_tab = match self.tab {
            CredentialsTab::Https => 0,
            CredentialsTab::Ssh => 1,
        };

        div()
            .id("credentials-dialog-body")
            .flex()
            .flex_col()
            .gap_3()
            .child(
                TabBar::new("credentials-tabs")
                    .outline()
                    .small()
                    .selected_index(selected_tab)
                    .child(
                        Tab::new()
                            .min_h(px(30.))
                            .aria_label(message("credentials_tab_https"))
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(Icon::new(assets::IconName::Lock).xsmall())
                                    .child(message("credentials_tab_https")),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.tab = CredentialsTab::Https;
                                this.feedback = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Tab::new()
                            .min_h(px(30.))
                            .aria_label(message("credentials_tab_ssh"))
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(Icon::new(assets::IconName::ShieldCheck).xsmall())
                                    .child(message("credentials_tab_ssh")),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.tab = CredentialsTab::Ssh;
                                this.feedback = None;
                                cx.notify();
                            })),
                    ),
            )
            .when_some(self.feedback.clone(), |panel, feedback| {
                let (bg, fg, border) = status_colors(feedback.tone, dark);
                let icon = match feedback.tone {
                    StatusTone::Success => IconName::CircleCheck,
                    StatusTone::Danger => IconName::CircleX,
                    StatusTone::Warning => IconName::TriangleAlert,
                };
                let role = if feedback.tone == StatusTone::Danger {
                    Role::Alert
                } else {
                    Role::Status
                };
                panel.child(
                    h_flex()
                        .id("credentials-feedback")
                        .role(role)
                        .aria_label(feedback.text.clone())
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .border_1()
                        .bg(bg)
                        .border_color(border)
                        .text_color(fg)
                        .text_xs()
                        .child(Icon::new(icon).xsmall().flex_shrink_0())
                        .child(Label::new(feedback.text).whitespace_normal().flex_1()),
                )
            })
            .child(
                div()
                    .id("credentials-scroll")
                    .max_h(max_body_height)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .pr_1()
                    .child(match self.tab {
                        CredentialsTab::Https => self.render_https_tab(cx),
                        CredentialsTab::Ssh => self.render_ssh_tab(cx),
                    })
                    .vertical_scrollbar(&self.scroll),
            )
            .child(
                h_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_end()
                    .gap_2()
                    .when(
                        self.tab == CredentialsTab::Ssh
                            && self.auto_retry_on_sign_in
                            && self.on_authenticated.is_some(),
                        |footer| {
                            let callback = self.on_authenticated.clone();
                            footer.child(
                                Button::new("credentials-ssh-retry")
                                    .primary()
                                    .small()
                                    .icon(IconName::RefreshCw)
                                    .label(message("dashboard_batch_retry"))
                                    .disabled(self.busy())
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        if let Some(cb) = &callback {
                                            cb(w, cx);
                                        }
                                    }),
                            )
                        },
                    )
                    .child(
                        Button::new("credentials-close")
                            .outline()
                            .small()
                            .label(message("credentials_close"))
                            .track_focus(&self.close_focus)
                            .disabled(self.busy())
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    ),
            )
    }
}
