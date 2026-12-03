use super::*;
use crate::{
    git::export::{ArchiveExport, ArchiveFormat, ArchiveVersion},
    ui::LatestGitRead,
};
use gpui_kit::component::WindowExt;
use std::{ffi::OsStr, io, sync::atomic::Ordering};

impl Organization {
    pub(super) fn archive_button(&self, w: &mut Window, cx: &mut Context<Self>) -> Button {
        let focus = w
            .use_keyed_state("organize-archive-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        button("organize-archive", "archive_title")
            .track_focus(&focus)
            .disabled(self.running || self.loading || self.load_error.is_some())
            .on_click(cx.listener(move |this, _, w, cx| {
                w.focus(&focus, cx);
                ArchiveView::open(this.tree.clone(), w, cx);
            }))
    }
}

struct ArchiveView {
    tree: Worktree,
    revision: Entity<InputState>,
    version: Option<ArchiveVersion>,
    read: LatestGitRead,
    write: Option<(Arc<AtomicBool>, String)>,
    feedback: Option<(Role, SharedString)>,
    resolve_focus: FocusHandle,
    zip_focus: FocusHandle,
    tar_focus: FocusHandle,
    close_focus: FocusHandle,
}

impl Drop for ArchiveView {
    fn drop(&mut self) {
        if let Some((cancel, _)) = &self.write {
            cancel.store(true, Ordering::Release);
        }
    }
}

impl ArchiveView {
    fn open(tree: Worktree, w: &mut Window, cx: &mut App) {
        let view = cx.new(|cx| {
            let revision = cx.new(|cx| {
                let mut input = InputState::new(w, cx);
                input.set_value("HEAD", w, cx);
                input
            });
            cx.subscribe_in(
                &revision,
                w,
                |this: &mut Self, _, event, w, cx| match event {
                    InputEvent::Change => {
                        this.read.cancel();
                        this.version = None;
                        this.feedback = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.resolve(w, cx),
                    _ => (),
                },
            )
            .detach();
            Self {
                tree,
                revision,
                version: None,
                read: LatestGitRead::default(),
                write: None,
                feedback: None,
                resolve_focus: cx.focus_handle(),
                zip_focus: cx.focus_handle(),
                tar_focus: cx.focus_handle(),
                close_focus: cx.focus_handle(),
            }
        });
        let focus = view.read(cx).revision.read(cx).focus_handle(cx);
        w.open_dialog(cx, move |dialog, _, _| {
            let confirming = view.clone();
            let closing = view.clone();
            dialog
                .title(heading("archive-title", "archive_title"))
                .width(px(600.))
                .close_button(false)
                .overlay_closable(false)
                .on_ok(move |_, w, cx| {
                    confirming.update(cx, |this, cx| {
                        if this.resolve_focus.is_focused(w) {
                            this.resolve(w, cx);
                        } else if this.zip_focus.is_focused(w) {
                            this.choose_path(ArchiveFormat::Zip, w, cx);
                        } else if this.tar_focus.is_focused(w) {
                            this.choose_path(ArchiveFormat::Tar, w, cx);
                        } else if this.close_focus.is_focused(w) {
                            return this.cancel_or_close(cx);
                        }
                        false
                    })
                })
                .on_cancel(move |_, _, cx| closing.update(cx, |this, cx| this.cancel_or_close(cx)))
                .child(view.clone())
        });
        w.on_next_frame(move |w, cx| w.focus(&focus, cx));
    }

    fn resolve(&mut self, w: &Window, cx: &mut Context<Self>) {
        let revision = self.revision.read(cx).value().trim().to_owned();
        if revision.is_empty() || self.write.is_some() {
            return;
        }
        self.version = None;
        self.feedback = None;
        let tree = self.tree.clone();
        let request = self.read.start();
        let cancel = request.clone();
        let job = cx
            .background_executor()
            .spawn(async move { ArchiveVersion::resolve(&tree, OsStr::new(&revision), &cancel) });
        cx.spawn_in(w, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if !this.read.finish(&request) {
                    return;
                }
                match result {
                    Ok(version) => {
                        this.version = Some(version);
                        let focus = this.zip_focus.clone();
                        w.on_next_frame(move |w, cx| w.focus(&focus, cx));
                    }
                    Err(error) => this.failed("archive_version_failed", error, None),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn choose_path(&mut self, format: ArchiveFormat, w: &mut Window, cx: &mut Context<Self>) {
        if self.read.pending() || self.write.is_some() {
            return;
        }
        let Some(version) = self.version.clone() else {
            return;
        };
        let (extension, focus) = match format {
            ArchiveFormat::Zip => ("zip", self.zip_focus.clone()),
            ArchiveFormat::Tar => ("tar", self.tar_focus.clone()),
        };
        w.focus(&focus, cx);
        self.feedback = None;
        let request = self.read.start();
        let pick =
            cx.prompt_for_new_path(&self.tree.root_path, Some(&format!("version.{extension}")));
        let executor = cx.background_executor().clone();
        cx.spawn_in(w, async move |view, cx| {
            let picked = pick
                .await
                .map_err(io::Error::other)
                .and_then(|pick| pick.map_err(io::Error::other));
            let mut destination = None;
            let reply = match picked {
                Ok(Some(path)) => {
                    destination = Some(path.display().to_string());
                    let version = version.clone();
                    executor
                        .spawn(async move { version.prepare(format, &path) })
                        .await
                        .map(Some)
                }
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            let _ = view.update_in(cx, |this, w, cx| {
                if !this.read.finish(&request) {
                    return;
                }
                match reply {
                    Ok(Some(export)) => this.confirm(export, &version, extension, w, cx),
                    Ok(None) => this.feedback = Some((Role::Status, message("archive_cancelled"))),
                    Err(error) => {
                        this.failed("archive_failed", error.into(), destination.as_deref())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm(
        &self,
        export: ArchiveExport,
        version: &ArchiveVersion,
        extension: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = format!(
            "{}\n{}  {}\n{}  {}\n{}  {}",
            self.tree.root_path.display(),
            message("archive_commit"),
            version.commit_id(),
            message("archive_format"),
            extension.to_ascii_uppercase(),
            message("archive_destination"),
            export.destination().display(),
        );
        let view = cx.entity().downgrade();
        confirm_target(
            w,
            cx,
            message("archive_export"),
            scope.into(),
            move |w, cx| {
                let _ = view.update(cx, |this, cx| this.export(export, w, cx));
            },
        );
    }

    fn export(&mut self, export: ArchiveExport, w: &mut Window, cx: &mut Context<Self>) {
        let path = export.destination().display().to_string();
        let cancel = Arc::new(AtomicBool::new(false));
        self.write = Some((cancel.clone(), path.clone()));
        let job = cx
            .background_executor()
            .spawn(async move { export.export(&cancel) });
        cx.spawn_in(w, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.write = None;
                match result {
                    Ok(()) => this.status("archive_saved", &path),
                    Err(GitError::Cancelled) => this.status("archive_cancelled", &path),
                    Err(error) => this.failed("archive_failed", error, Some(&path)),
                }
                let focus = this.close_focus.clone();
                w.on_next_frame(move |w, cx| w.focus(&focus, cx));
                cx.notify();
            });
        })
        .detach();
        let focus = self.close_focus.clone();
        w.on_next_frame(move |w, cx| w.focus(&focus, cx));
        cx.notify();
    }

    fn cancel_or_close(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some((cancel, _)) = &self.write {
            cancel.store(true, Ordering::Release);
            cx.notify();
            return false;
        }
        self.read.cancel();
        true
    }

    fn status(&mut self, key: &'static str, path: &str) {
        self.feedback = Some((Role::Status, format!("{}\n{path}", message(key)).into()));
    }

    fn failed(&mut self, key: &'static str, error: GitError, path: Option<&str>) {
        let summary = match &error {
            GitError::Io(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                message("archive_exists")
            }
            GitError::Io(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                message("archive_permission")
            }
            _ => message(key),
        };
        let detail = match path {
            Some(path) => format!("{summary}\n{path}\n{error}"),
            None => format!("{summary}\n{error}"),
        };
        self.feedback = Some((Role::Alert, detail.into()));
    }
}

impl Render for ArchiveView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let writable = self.write.is_none();
        let reading = self.read.pending();
        let format_ready = writable && !reading && self.version.is_some();
        let revision = self.revision.read(cx).value();
        let progress = self
            .write
            .as_ref()
            .map(|(cancel, path)| {
                let status = if cancel.load(Ordering::Acquire) {
                    "archive_cancelling"
                } else {
                    "archive_writing"
                };
                format!("{}\n{path}", message(status)).into()
            })
            .or_else(|| {
                reading.then(|| {
                    message(if self.version.is_some() {
                        "archive_selecting"
                    } else {
                        "archive_reading"
                    })
                })
            });
        let pending = progress.is_some();
        let feedback = progress
            .map(|text| (Role::Status, text))
            .or_else(|| self.feedback.clone());
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                Label::new(
                    dunce::simplified(&self.tree.root_path)
                        .display()
                        .to_string(),
                )
                .text_size(px(12.))
                .text_color(cx.theme().muted_foreground),
            )
            .child(
                row()
                    .items_end()
                    .child(
                        div().min_w(px(220.)).flex_1().child(
                            Field::new()
                                .label_fn(|_, _| Label::new(message("archive_revision")))
                                .child(
                                    Input::new(&self.revision)
                                        .aria_label(message("archive_revision"))
                                        .disabled(!writable),
                                ),
                        ),
                    )
                    .child(
                        Button::new("archive-resolve")
                            .when(!format_ready, |button| button.primary())
                            .when(format_ready, |button| button.outline())
                            .label(message("archive_resolve"))
                            .track_focus(&self.resolve_focus)
                            .disabled(!writable || reading || revision.trim().is_empty())
                            .on_click(cx.listener(|this, _, w, cx| this.resolve(w, cx))),
                    ),
            )
            .when_some(self.version.as_ref(), |this, version| {
                this.child(
                    div()
                        .id("archive-commit")
                        .role(Role::Group)
                        .aria_label(format!(
                            "{}  {}",
                            message("archive_commit"),
                            version.commit_id()
                        ))
                        .min_w_0()
                        .bg(cx.theme().muted)
                        .px_3()
                        .py_2()
                        .child(
                            Label::new(message("archive_commit"))
                                .text_size(px(12.))
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            Label::new(version.commit_id().to_owned())
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(12.)),
                        ),
                )
            })
            .child(
                row()
                    .child(
                        Button::new("archive-zip")
                            .primary()
                            .label(message("archive_save_zip"))
                            .track_focus(&self.zip_focus)
                            .disabled(!format_ready)
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.choose_path(ArchiveFormat::Zip, w, cx)
                            })),
                    )
                    .child(
                        Button::new("archive-tar")
                            .outline()
                            .label(message("archive_save_tar"))
                            .track_focus(&self.tar_focus)
                            .disabled(!format_ready)
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.choose_path(ArchiveFormat::Tar, w, cx)
                            })),
                    ),
            )
            .when_some(feedback, |this, (role, label)| {
                this.child(
                    div()
                        .id("archive-feedback-scroll")
                        .max_h((w.viewport_size().height - px(450.)).max(px(52.)))
                        .overflow_y_scrollbar()
                        .child(operation_feedback(
                            "archive-feedback",
                            role,
                            label,
                            pending,
                            cx,
                        )),
                )
            })
            .child(
                div().flex().justify_end().child(
                    Button::new("archive-close")
                        .label(message(if writable {
                            "files_close"
                        } else {
                            "diff_cancel"
                        }))
                        .track_focus(&self.close_focus)
                        .on_click(cx.listener(|this, _, w, cx| {
                            if this.cancel_or_close(cx) {
                                w.close_dialog(cx);
                            }
                        })),
                ),
            )
    }
}
