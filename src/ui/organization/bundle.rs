use super::{Organization, button, confirm_target, heading, message, operation_feedback, row};
use crate::{
    git::{
        GitError,
        bundle::{BundleError, BundleExport, BundleImport, BundleRef, export_refs},
        repository::{RefreshQueue, Worktree},
    },
    ui::{LatestGitRead, repository_actions::diagnostic},
};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        input::{InputEvent, InputState},
        label::Label,
        scroll::ScrollableElement,
        spinner::Spinner,
    },
    prelude::*,
    *,
};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) struct BundleControls {
    read: LatestGitRead,
    panel: Option<Panel>,
    name: Entity<InputState>,
    export_focus: FocusHandle,
    import_focus: FocusHandle,
    first_ref_focus: FocusHandle,
    phase: Option<&'static str>,
    stop: Option<Arc<AtomicBool>>,
    result: Option<(Role, SharedString)>,
}

enum Panel {
    Export {
        refs: Vec<BundleRef>,
        selected: BTreeSet<OsString>,
    },
    Import {
        preview: Arc<BundleImport>,
        selected: Option<BundleRef>,
        kind: RefKind,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefKind {
    Branch,
    Tag,
}

impl RefKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Branch => "refs/heads/",
            Self::Tag => "refs/tags/",
        }
    }
}

impl BundleControls {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Organization>) -> Self {
        let name = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe(&name, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self {
            read: LatestGitRead::default(),
            panel: None,
            name,
            export_focus: cx.focus_handle().tab_stop(true),
            import_focus: cx.focus_handle().tab_stop(true),
            first_ref_focus: cx.focus_handle().tab_stop(true),
            phase: None,
            stop: None,
            result: None,
        }
    }

    fn error(&mut self, error: BundleError) {
        if matches!(error, BundleError::Git(GitError::Cancelled)) {
            self.result = Some((Role::Status, message("bundle_cancelled")));
        } else {
            self.result = Some((Role::Alert, bundle_error(&error)));
        }
    }
}

impl Organization {
    pub(in crate::ui) fn cancel_bundle_reads(&mut self, cx: &mut Context<Self>) {
        if self.bundle.read.pending() {
            self.bundle.read.cancel();
            self.bundle.phase = None;
            cx.notify();
        }
        self.bundle.panel = None;
    }

    fn load_bundle_panel(
        &mut self,
        phase: &'static str,
        fallback_focus: FocusHandle,
        load: impl FnOnce(&Worktree, &AtomicBool) -> Result<Panel, BundleError> + Send + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = self.bundle.read.start();
        let cancel = request.clone();
        let tree = self.tree.clone();
        self.bundle.panel = None;
        self.bundle.result = None;
        self.bundle.phase = Some(phase);
        let task = cx
            .background_executor()
            .spawn(async move { load(&tree, &cancel) });
        cx.spawn_in(w, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if !this.bundle.read.finish(&request) {
                    return;
                }
                this.bundle.phase = None;
                match result {
                    Ok(panel) => {
                        let focus = match &panel {
                            Panel::Export { refs, .. } if refs.is_empty() => fallback_focus,
                            _ => this.bundle.first_ref_focus.clone(),
                        };
                        this.bundle.panel = Some(panel);
                        w.on_next_frame(move |w, cx| w.focus(&focus, cx));
                    }
                    Err(error) => {
                        this.bundle.error(error);
                        w.focus(&fallback_focus, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open_bundle_export(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.load_bundle_panel(
            "bundle_loading_refs",
            self.bundle.export_focus.clone(),
            |tree, cancel| {
                Ok(Panel::Export {
                    refs: export_refs(tree, cancel)?,
                    selected: BTreeSet::new(),
                })
            },
            w,
            cx,
        );
    }

    fn open_bundle_import(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(message("bundle_select_file")),
        });
        self.bundle.read.cancel();
        self.bundle.phase = None;
        self.bundle.result = None;
        self.running = true;
        cx.spawn_in(w, async move |view, cx| {
            let picked = pick.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.running = false;
                let focus = this.bundle.import_focus.clone();
                w.focus(&focus, cx);
                match picked.map(|result| {
                    result.map(|paths| paths.and_then(|paths| paths.into_iter().next()))
                }) {
                    Ok(Ok(Some(path))) => {
                        this.load_bundle_panel(
                            "bundle_preflighting",
                            focus,
                            move |tree, cancel| {
                                Ok(Panel::Import {
                                    preview: Arc::new(BundleImport::preflight(
                                        tree, &path, cancel,
                                    )?),
                                    selected: None,
                                    kind: RefKind::Branch,
                                })
                            },
                            w,
                            cx,
                        );
                    }
                    Ok(Ok(_)) => {
                        this.bundle.result = Some((Role::Status, message("bundle_cancelled")))
                    }
                    _ => this.bundle.result = Some((Role::Alert, message("bundle_picker_failed"))),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn choose_bundle_output(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Panel::Export { refs, selected }) = &self.bundle.panel else {
            return;
        };
        let refs: Vec<_> = refs
            .iter()
            .filter(|reference| selected.contains(&reference.name))
            .cloned()
            .collect();
        if refs.is_empty() {
            return;
        }
        let scope = refs.iter().map(ref_label).collect::<Vec<_>>().join("\n");
        let tree = self.tree.clone();
        let pick = cx.prompt_for_new_path(&tree.root_path, Some("history.bundle"));
        let executor = cx.background_executor().clone();
        self.bundle.result = None;
        self.running = true;
        cx.spawn_in(w, async move |view, cx| {
            let picked = pick.await;
            let result = match picked {
                Ok(Ok(Some(path))) => {
                    executor
                        .spawn(async move { BundleExport::capture(tree, refs, &path).map(Some) })
                        .await
                }
                Ok(Ok(None)) => Ok(None),
                _ => {
                    let _ = view.update(cx, |this, cx| {
                        this.running = false;
                        this.bundle.result = Some((Role::Alert, message("bundle_picker_failed")));
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = view.update_in(cx, |this, w, cx| {
                this.running = false;
                match result {
                    Ok(Some(export)) => {
                        let detail = format!(
                            "{}\n{}\n{}",
                            export.path().display(),
                            scope,
                            message("bundle_disclosure")
                        );
                        this.confirm_bundle(
                            "bundle_export",
                            "bundle_exporting",
                            detail,
                            move |queue, cancel| export.write(queue, cancel),
                            w,
                            cx,
                        );
                    }
                    Ok(None) => {
                        this.bundle.result = Some((Role::Status, message("bundle_cancelled")))
                    }
                    Err(error) => this.bundle.error(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_bundle_import(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Panel::Import {
            preview,
            selected: Some(source),
            kind,
        }) = &self.bundle.panel
        else {
            return;
        };
        let name = self.bundle.name.read(cx).value();
        if name.is_empty() {
            return;
        }
        let destination = format!("{}{name}", kind.prefix());
        let detail = format!(
            "{}\n{}\n{}  →  {destination}",
            preview.path().display(),
            message("bundle_mapping"),
            ref_label(source)
        );
        let preview = preview.clone();
        let from = source.name.clone();
        self.confirm_bundle(
            "bundle_import",
            "bundle_importing",
            detail,
            move |queue, cancel| preview.import(&from, destination.as_ref(), queue, cancel),
            w,
            cx,
        );
    }

    fn confirm_bundle(
        &self,
        label: &'static str,
        phase: &'static str,
        detail: String,
        apply: impl FnOnce(&RefreshQueue, &AtomicBool) -> Result<(), BundleError> + Send + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let scope = format!(
            "{}\n{}\n{}\n\n{}",
            self.tree.root_path.display(),
            message("bundle_repository"),
            self.tree.common_git_dir.display(),
            detail,
        );
        confirm_target(w, cx, message(label), scope.into(), move |_, cx| {
            let _ = view.update(cx, |this, cx| this.run_bundle(phase, detail, apply, cx));
        });
    }

    fn run_bundle(
        &mut self,
        phase: &'static str,
        detail: String,
        apply: impl FnOnce(&RefreshQueue, &AtomicBool) -> Result<(), BundleError> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.running || self.bundle.read.pending() {
            return;
        }
        let cancel = Arc::<AtomicBool>::default();
        let queue = self.queue.clone();
        self.running = true;
        self.bundle.phase = Some(phase);
        self.bundle.result = None;
        self.bundle.stop = Some(cancel.clone());
        let task = cx
            .background_executor()
            .spawn(async move { apply(&queue, &cancel) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.running = false;
                this.bundle.stop = None;
                this.bundle.phase = None;
                match result {
                    Ok(()) => {
                        this.bundle.result = Some((
                            Role::Status,
                            format!("{}\n{detail}", message("organize_done")).into(),
                        ))
                    }
                    Err(error) => this.bundle.error(error),
                }
                this.reload(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn bundle_controls(&self, cx: &Context<Self>) -> impl IntoElement {
        let state = &self.bundle;
        let blocked = self.loading || self.running || self.load_error.is_some();
        let layout = div()
            .id("organize-bundle")
            .flex()
            .flex_col()
            .gap_2()
            .mt_1()
            .pt_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .gap_3()
                    .child(heading("organize-bundle-title", "bundle_title"))
                    .child(
                        button("bundle-export-entry", "bundle_export")
                            .track_focus(&state.export_focus)
                            .disabled(blocked)
                            .on_click(cx.listener(|this, _, w, cx| this.open_bundle_export(w, cx))),
                    )
                    .child(
                        button("bundle-import-entry", "bundle_import")
                            .track_focus(&state.import_focus)
                            .disabled(blocked)
                            .on_click(cx.listener(|this, _, w, cx| this.open_bundle_import(w, cx))),
                    ),
            );
        let layout = if let Some(phase) = state.phase {
            let stop_requested = state
                .stop
                .as_ref()
                .is_some_and(|cancel| cancel.load(Ordering::Acquire));
            let status = message(if stop_requested {
                "bundle_stopping"
            } else {
                phase
            });
            layout.child(
                row()
                    .child(
                        div()
                            .id("bundle-progress")
                            .role(Role::Status)
                            .aria_label(status.clone())
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(Spinner::new().small())
                            .child(Label::new(status)),
                    )
                    .child(
                        button("bundle-stop", "diff_cancel")
                            .disabled(stop_requested)
                            .on_click(cx.listener(move |this, _, w, cx| {
                                if let Some(cancel) = &this.bundle.stop {
                                    cancel.store(true, Ordering::Release);
                                } else {
                                    this.bundle.read.cancel();
                                    this.bundle.phase = None;
                                    this.bundle.result =
                                        Some((Role::Status, message("bundle_cancelled")));
                                    let entry = if phase == "bundle_loading_refs" {
                                        &this.bundle.export_focus
                                    } else {
                                        &this.bundle.import_focus
                                    };
                                    w.focus(entry, cx);
                                }
                                cx.notify();
                            })),
                    ),
            )
        } else {
            layout
        };
        let layout = match &state.panel {
            Some(Panel::Export { refs, selected }) => layout
                .child(Label::new(message(if refs.is_empty() {
                    "bundle_no_refs"
                } else {
                    "bundle_choose_refs"
                })))
                .when(!refs.is_empty(), |layout| {
                    layout
                        .child(self.bundle_ref_list(
                            refs,
                            |reference| selected.contains(&reference.name),
                            blocked,
                            cx,
                        ))
                        .child(
                            Label::new(message("bundle_disclosure"))
                                .text_color(cx.theme().muted_foreground),
                        )
                })
                .child(
                    row()
                        .when(!refs.is_empty(), |actions| {
                            actions.child(
                                Button::new("bundle-choose-output")
                                    .primary()
                                    .label(message("bundle_choose_output"))
                                    .disabled(blocked || selected.is_empty())
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.choose_bundle_output(w, cx)
                                    })),
                            )
                        })
                        .child(self.close_bundle_button(false, blocked, cx)),
                ),
            Some(Panel::Import {
                preview,
                selected,
                kind,
            }) => {
                let refs: Vec<_> = preview.references().cloned().collect();
                let kind = *kind;
                layout
                    .child(Label::new(preview.path().display().to_string()))
                    .child(Label::new(message("bundle_select_source")))
                    .child(self.bundle_ref_list(
                        &refs,
                        |reference| selected.as_ref() == Some(reference),
                        blocked,
                        cx,
                    ))
                    .child(
                        row()
                            .child(bundle_kind_button(RefKind::Branch, kind, blocked, cx))
                            .child(bundle_kind_button(RefKind::Tag, kind, blocked, cx)),
                    )
                    .child(Label::new(format!(
                        "{}{}",
                        kind.prefix(),
                        state.name.read(cx).value()
                    )))
                    .child(self.field(&state.name, "bundle_destination_name"))
                    .child(
                        row()
                            .child(
                                Button::new("bundle-confirm-import")
                                    .primary()
                                    .label(message("bundle_review_import"))
                                    .disabled(
                                        blocked
                                            || selected.is_none()
                                            || state.name.read(cx).value().is_empty(),
                                    )
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.confirm_bundle_import(w, cx)
                                    })),
                            )
                            .child(self.close_bundle_button(true, blocked, cx)),
                    )
            }
            None => layout,
        };
        layout.when_some(state.result.clone(), |layout, (role, text)| {
            layout.child(operation_feedback("bundle-result", role, text, false, cx))
        })
    }

    fn bundle_ref_list(
        &self,
        refs: &[BundleRef],
        selected: impl Fn(&BundleRef) -> bool,
        blocked: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("bundle-refs")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(204.))
            .overflow_y_scrollbar()
            .children(refs.iter().enumerate().map(|(index, reference)| {
                let active = selected(reference);
                let display = ref_label(reference);
                let reference = reference.clone();
                Button::new(("bundle-ref", index))
                    .ghost()
                    .w_full()
                    .h(px(46.))
                    .justify_start()
                    .accessibility_label(display.clone())
                    .tooltip(display)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                Label::new(reference.name.to_string_lossy().into_owned())
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate(),
                            )
                            .child(
                                Label::new(reference.object_id.clone())
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate(),
                            ),
                    )
                    .toggled(active)
                    .disabled(blocked)
                    .when(index == 0, |button| {
                        button.track_focus(&self.bundle.first_ref_focus)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match &mut this.bundle.panel {
                            Some(Panel::Export { selected, .. }) => {
                                if !selected.remove(&reference.name) {
                                    selected.insert(reference.name.clone());
                                }
                            }
                            Some(Panel::Import { selected, kind, .. }) => {
                                *selected = Some(reference.clone());
                                *kind = if reference
                                    .name
                                    .as_encoded_bytes()
                                    .starts_with(RefKind::Tag.prefix().as_bytes())
                                {
                                    RefKind::Tag
                                } else {
                                    RefKind::Branch
                                };
                            }
                            None => return,
                        }
                        this.bundle.result = None;
                        cx.notify();
                    }))
            }))
    }

    fn close_bundle_button(
        &self,
        importing: bool,
        blocked: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        button("bundle-close-panel", "bundle_close_preview")
            .disabled(blocked)
            .on_click(cx.listener(move |this, _, w, cx| {
                let focus = if importing {
                    &this.bundle.import_focus
                } else {
                    &this.bundle.export_focus
                };
                w.focus(focus, cx);
                this.bundle.panel = None;
                this.bundle.result = None;
                cx.notify();
            }))
    }
}

fn bundle_kind_button(
    kind: RefKind,
    selected: RefKind,
    blocked: bool,
    cx: &Context<Organization>,
) -> impl IntoElement {
    let label = match kind {
        RefKind::Branch => "bundle_new_branch",
        RefKind::Tag => "bundle_new_tag",
    };
    button(label, label)
        .toggled(selected == kind)
        .disabled(blocked)
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(Panel::Import { kind: selected, .. }) = &mut this.bundle.panel {
                *selected = kind;
                cx.notify();
            }
        }))
}

fn ref_label(reference: &BundleRef) -> String {
    format!(
        "{}\n{}",
        reference.name.to_string_lossy(),
        reference.object_id
    )
}

fn bundle_error(error: &BundleError) -> SharedString {
    let (key, detail) = match error {
        BundleError::Git(error) => return diagnostic(error).into(),
        BundleError::InvalidHeader => ("bundle_invalid_header", String::new()),
        BundleError::UnsupportedFormat => ("bundle_unsupported_format", String::new()),
        BundleError::MissingPrerequisites(ids) => ("bundle_missing_prerequisites", ids.join("\n")),
        BundleError::Preflight(error) => ("bundle_preflight_failed", diagnostic(error)),
        BundleError::Payload(error) => ("bundle_payload_failed", diagnostic(error)),
        BundleError::InvalidSelection => ("bundle_invalid_selection", String::new()),
        BundleError::RefExists => ("bundle_ref_exists", String::new()),
        BundleError::CheckedOut => ("bundle_branch_checked_out", String::new()),
        BundleError::OutputExists => ("bundle_output_exists", String::new()),
        BundleError::StaleFile => ("bundle_stale_file", String::new()),
        BundleError::StaleRefs => ("bundle_stale_refs", String::new()),
        BundleError::StaleRepository => ("changes_stale", String::new()),
    };
    if detail.is_empty() {
        message(key)
    } else {
        format!("{}\n{detail}", message(key)).into()
    }
}
