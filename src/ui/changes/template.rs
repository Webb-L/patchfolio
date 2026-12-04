mod conventional;

use super::{ChangesView, commit_template};
use crate::ui::{context_menu::target_item, message};
use conventional::{Conventional, SUBJECT_LIMIT};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Input, InputState, Textarea, TextareaState},
        label::Label,
        menu::{DropdownMenu, PopupMenuItem},
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};
use rust_i18n::t;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy)]
pub(super) enum TemplateAction {
    Load,
    Choose,
    Clear,
}

impl ChangesView {
    pub(super) fn template_action(
        &mut self,
        action: TemplateAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.template_read.is_some() || self.writing {
            return;
        }
        let pick = matches!(action, TemplateAction::Choose).then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(message("changes_template_choose")),
            })
        });
        let flag = Arc::new(AtomicBool::new(false));
        self.template_read = Some(flag.clone());
        let tree = self.tree.clone();
        let queue = self.queue.clone();
        let executor = cx.background_executor().clone();
        cx.spawn_in(w, async move |view, cx| {
            let result = async {
                let selected = if let Some(pick) = pick {
                    let paths = pick
                        .await
                        .map_err(|error| error.to_string())?
                        .map_err(|error| error.to_string())?;
                    let Some(path) = paths.and_then(|paths| paths.into_iter().next()) else {
                        return Ok(None);
                    };
                    Some(path)
                } else {
                    None
                };
                if flag.load(Ordering::Acquire) {
                    return Ok(None);
                }
                let cancel = flag.clone();
                executor
                    .spawn(async move {
                        if !matches!(action, TemplateAction::Load) {
                            commit_template::configure(&tree, selected.as_deref(), &queue)
                                .map_err(|error| error.to_string())?;
                        }
                        commit_template::load(&tree, &cancel)
                            .map(Some)
                            .map_err(|error| error.to_string())
                    })
                    .await
            }
            .await;
            let _ = view.update_in(cx, |this, _, cx| {
                this.template_read = None;
                match result {
                    Ok(Some(template)) => {
                        this.configured_template = template;
                        if !matches!(action, TemplateAction::Load) {
                            this.notice = Some((
                                if matches!(action, TemplateAction::Clear) {
                                    "changes_template_cleared"
                                } else {
                                    "changes_template_saved"
                                },
                                String::new(),
                            ));
                        } else if this
                            .notice
                            .as_ref()
                            .is_some_and(|(key, _)| *key == "changes_template_error")
                        {
                            this.notice = None;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => this.notice = Some(("changes_template_error", error)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn template_button(&self, compact: bool, cx: &Context<Self>) -> impl IntoElement {
        Button::new("commit-template")
            .when(compact, |button| button.small())
            .label(message("changes_template"))
            .disabled(self.writing || self.template_read.is_some())
            .on_click(cx.listener(|this, _, w, cx| this.open_template(w, cx)))
    }

    fn open_template(&self, w: &mut Window, cx: &mut Context<Self>) {
        let source = self.draft.read(cx).value();
        let seed = if source.trim().is_empty() {
            self.configured_template
                .as_ref()
                .map_or("", |template| template.text.as_str())
        } else {
            source.as_str()
        };
        let seed = Conventional::parse(seed);
        let owner = cx.entity();
        let form = cx.new(|cx| {
            cx.observe(&owner, |_, _, cx| cx.notify()).detach();
            CommitForm::new(owner.downgrade(), source, seed, w, cx)
        });
        let field = form.read(cx).description.read(cx).focus_handle(cx);
        w.open_dialog(cx, move |dialog, w, _| {
            let apply = form.clone();
            dialog
                .title(message("changes_template"))
                .width((w.viewport_size().width - px(32.)).min(px(620.)))
                .overlay_closable(false)
                .on_ok(move |_, w, cx| {
                    if !apply.read(cx).confirm_focus.is_focused(w) {
                        return false;
                    }
                    apply.update(cx, |form, cx| form.apply(w, cx))
                })
                .child(form.clone())
        });
        w.on_next_frame(move |w, cx| {
            if w.has_active_dialog(cx) {
                w.focus(&field, cx);
            }
        });
    }
}

struct CommitForm {
    owner: WeakEntity<ChangesView>,
    source: SharedString,
    initial: Conventional,
    kind: String,
    breaking: bool,
    scope: Entity<InputState>,
    description: Entity<InputState>,
    body: Entity<TextareaState>,
    footer: Entity<TextareaState>,
    confirm_focus: FocusHandle,
    error: Option<&'static str>,
}

impl CommitForm {
    fn new(
        owner: WeakEntity<ChangesView>,
        source: SharedString,
        initial: Conventional,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let scope = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder(message("changes_template_scope_hint"))
                .default_value(initial.scope.clone())
        });
        let description =
            cx.new(|cx| InputState::new(w, cx).default_value(initial.description.clone()));
        let body = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(2, 4)
                .default_value(initial.body.clone())
        });
        let footer = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(2, 4)
                .placeholder(message("changes_template_footer_hint"))
                .default_value(initial.footer.clone())
        });
        cx.observe(&scope, |_, _, cx| cx.notify()).detach();
        cx.observe(&description, |_, _, cx| cx.notify()).detach();
        Self {
            owner,
            source,
            kind: initial.kind.clone(),
            breaking: initial.breaking,
            initial,
            scope,
            description,
            body,
            footer,
            confirm_focus: cx.focus_handle().tab_stop(true),
            error: None,
        }
    }

    fn current(&self, cx: &App) -> Conventional {
        Conventional {
            kind: self.kind.clone(),
            scope: self.scope.read(cx).value().to_string(),
            breaking: self.breaking,
            description: self.description.read(cx).value().to_string(),
            body: self.body.read(cx).value().to_string(),
            footer: self.footer.read(cx).value().to_string(),
        }
    }

    fn validation(&self, draft: &Conventional, count: usize) -> Option<&'static str> {
        if count > SUBJECT_LIMIT {
            Some("changes_template_subject_limit")
        } else if draft.scope.contains(['(', ')']) {
            Some("changes_template_scope_invalid")
        } else if draft.kind.is_empty()
            && (draft.breaking
                || !draft.scope.trim().is_empty()
                || (self.source.trim().is_empty()
                    && !draft.description.trim().is_empty()
                    && !matches!(draft.description.as_str(), "Initial commit")
                    && !draft.description.starts_with("Merge branch ")
                    && !draft.description.starts_with("Revert ")))
        {
            Some("changes_template_type_required")
        } else {
            None
        }
    }

    fn apply(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let draft = self.current(cx);
        if draft.description.trim().is_empty()
            || self
                .validation(&draft, draft.subject().chars().count())
                .is_some()
        {
            return false;
        }
        let message = draft.message();
        let owner = self.owner.update(cx, |this, cx| {
            if this.writing || this.draft.read(cx).value() != self.source {
                return None;
            }
            if message != self.source.as_str() {
                this.draft
                    .update(cx, |draft, cx| draft.replace_all(message, w, cx));
            }
            this.notice = None;
            cx.notify();
            Some(this.draft.read(cx).focus_handle(cx))
        });
        if let Ok(Some(focus)) = owner {
            w.on_next_frame(move |w, cx| w.focus(&focus, cx));
            true
        } else {
            self.error = Some("changes_template_draft_changed");
            cx.notify();
            false
        }
    }

    fn fill_configured(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.source.trim().is_empty() || self.current(cx) != self.initial {
            return false;
        }
        let Some(template) = self.owner.upgrade().and_then(|owner| {
            owner
                .read(cx)
                .configured_template
                .as_ref()
                .map(|template| Conventional::parse(&template.text))
        }) else {
            return false;
        };
        self.kind.clone_from(&template.kind);
        self.breaking = template.breaking;
        self.scope.update(cx, |input, cx| {
            input.set_value(template.scope.as_str(), w, cx)
        });
        self.description.update(cx, |input, cx| {
            input.set_value(template.description.as_str(), w, cx)
        });
        self.body.update(cx, |input, cx| {
            input.set_value(template.body.as_str(), w, cx)
        });
        self.footer.update(cx, |input, cx| {
            input.set_value(template.footer.as_str(), w, cx)
        });
        self.initial = template;
        cx.notify();
        true
    }

    fn type_picker(&self, cx: &Context<Self>) -> impl IntoElement {
        let current = self.kind.clone();
        let label: SharedString = if current.is_empty() {
            message("changes_template_type_none")
        } else {
            current.clone().into()
        };
        let view = cx.entity().downgrade();
        Button::new("commit-template-type")
            .w_full()
            .label(label.clone())
            .accessibility_label(format!("{} · {label}", message("changes_template_type")))
            .on_click(|_, _, _| {})
            .dropdown_menu(move |mut menu, w, _| {
                for (kind, key) in [
                    ("", "changes_template_type_none"),
                    ("feat", "changes_template_type_feat"),
                    ("fix", "changes_template_type_fix"),
                    ("build", "changes_template_type_build"),
                    ("ci", "changes_template_type_ci"),
                    ("test", "changes_template_type_test"),
                    ("docs", "changes_template_type_docs"),
                    ("refactor", "changes_template_type_refactor"),
                    ("perf", "changes_template_type_perf"),
                    ("style", "changes_template_type_style"),
                    ("chore", "changes_template_type_chore"),
                    ("revert", "changes_template_type_revert"),
                ] {
                    let description = message(key);
                    let label = if kind.is_empty() {
                        description
                    } else {
                        format!("{kind} · {description}").into()
                    };
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(current == kind).on_click(
                        move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.kind = kind.to_owned();
                                cx.notify();
                            });
                        },
                    ));
                }
                menu.max_h(w.viewport_size().height * 0.6).scrollable(true)
            })
    }

    fn git_menu(&self, can_fill: bool, cx: &Context<Self>) -> impl IntoElement {
        let owner = self.owner.clone();
        let form = cx.entity().downgrade();
        Button::new("commit-template-git")
            .small()
            .ghost()
            .label(message("changes_template_git"))
            .on_click(|_, _, _| {})
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, w, cx| {
                let Some(view) = owner.upgrade() else {
                    return menu;
                };
                let state = view.read(cx);
                let enabled = state.template_read.is_none();
                let label = state.configured_template.as_ref().map_or_else(
                    || message("changes_template_unset"),
                    |template| template.path.display().to_string().into(),
                );
                menu = menu.label(label).item(target_item(
                    message("changes_template_fill_git"),
                    enabled && can_fill && state.configured_template.is_some(),
                    form.clone(),
                    |form, w, cx| form.fill_configured(w, cx),
                ));
                for (action, key) in [
                    (TemplateAction::Choose, "changes_template_choose"),
                    (TemplateAction::Load, "changes_template_reload"),
                    (TemplateAction::Clear, "changes_template_clear"),
                ] {
                    menu = menu.item(target_item(
                        message(key),
                        enabled,
                        owner.clone(),
                        move |this, w, cx| {
                            this.template_action(action, w, cx);
                            true
                        },
                    ));
                }
                menu.max_w((w.viewport_size().width - px(32.)).min(px(440.)))
            })
    }
}

impl Render for CommitForm {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.current(cx);
        let count = current.subject().chars().count();
        let invalid = self.validation(&current, count);
        let scope = message("changes_template_scope");
        let description = message("changes_template_description");
        let body = message("changes_template_body");
        let footer = message("changes_template_footer");
        let breaking = message("changes_template_breaking");
        let muted = cx.theme().muted_foreground;
        let feedback = self.owner.upgrade().and_then(|owner| {
            owner
                .read(cx)
                .notice
                .as_ref()
                .and_then(|(key, detail)| match *key {
                    "changes_template_saved" | "changes_template_cleared" => Some(message(key)),
                    "changes_template_error" => Some(format!("{} · {detail}", message(key)).into()),
                    _ => None,
                })
        });
        let can_fill = self.source.trim().is_empty() && current == self.initial;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("commit-template-fields")
                    .max_h((w.viewport_size().height - px(174.)).max(px(124.)))
                    .overflow_y_scrollbar()
                    .pr_1()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .gap_3()
                                    .child(
                                        div()
                                            .w(px(146.))
                                            .flex_none()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(Label::new(message("changes_template_type")))
                                            .child(self.type_picker(cx)),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(Label::new(scope.clone()))
                                            .child(Input::new(&self.scope).aria_label(scope)),
                                    ),
                            )
                            .child(
                                Checkbox::new("commit-template-breaking")
                                    .label(breaking.clone())
                                    .accessibility_label(breaking)
                                    .checked(self.breaking)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.breaking = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .justify_between()
                                            .items_center()
                                            .gap_2()
                                            .flex_wrap()
                                            .child(Label::new(description.clone()))
                                            .child(
                                                Label::new(t!(
                                                    "changes_template_subject_count",
                                                    count = count,
                                                    max = SUBJECT_LIMIT
                                                ))
                                                .text_xs()
                                                .text_color(if count > SUBJECT_LIMIT {
                                                    cx.theme().danger_foreground
                                                } else {
                                                    muted
                                                }),
                                            ),
                                    )
                                    .child(Input::new(&self.description).aria_label(description)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(Label::new(body.clone()))
                                    .child(Textarea::new(&self.body).aria_label(body)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(Label::new(footer.clone()))
                                    .child(Textarea::new(&self.footer).aria_label(footer)),
                            ),
                    ),
            )
            .children(
                self.error
                    .or(invalid)
                    .map(|key| Label::new(message(key)).text_color(cx.theme().danger_foreground)),
            )
            .children(feedback.map(|text| Label::new(text).text_xs().text_color(muted).truncate()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(self.git_menu(can_fill, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("cancel-template")
                                    .label(message("diff_cancel"))
                                    .on_click(|_, w, cx| w.close_dialog(cx)),
                            )
                            .child(
                                Button::new("apply-template")
                                    .primary()
                                    .label(message("changes_template_apply"))
                                    .track_focus(&self.confirm_focus)
                                    .disabled(
                                        current.description.trim().is_empty() || invalid.is_some(),
                                    )
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if this.apply(w, cx) {
                                            w.close_dialog(cx);
                                        }
                                    })),
                            ),
                    ),
            )
    }
}
