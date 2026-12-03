use super::*;
use crate::git::{
    history::notes::{NoteEdit, Notes, ReadOnly},
    repository::WriteError,
};
use crate::ui::context_menu::confirm_target;
use gpui_kit::{
    base::actions::{Cancel, Confirm},
    component::{
        WindowExt,
        alert::Alert,
        dialog::DialogClose,
        input::{Editor, EditorState, IndentInline, OutdentInline},
    },
};

impl FolderView {
    pub(super) fn notes_detail(
        &self,
        owner: usize,
        detail: &Entity<DiffView>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((_, commit)) = self.selected.as_ref().filter(|(selected, _)| {
            *selected == owner && self.compare_base.is_none() && self.members[owner].present
        }) else {
            return detail.clone().into_any_element();
        };
        let commit = commit.clone();
        let tree = self.members[owner].tree.clone();
        let focus = w
            .use_keyed_state("commit-notes-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                div().flex().justify_end().px_2().py_1().child(
                    Button::new("commit-notes")
                        .small()
                        .ghost()
                        .label(message("notes"))
                        .track_focus(&focus)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            if !this
                                .members
                                .get(owner)
                                .is_some_and(|member| member.present && member.tree == tree)
                                || this.compare_base.is_some()
                                || !this
                                    .selected
                                    .as_ref()
                                    .is_some_and(|(i, id)| *i == owner && id == &commit)
                            {
                                return;
                            }
                            let queue = this.queue.clone();
                            let view = this.members[owner]
                                .log
                                .notes
                                .entry(commit.clone())
                                .or_insert_with(|| {
                                    cx.new(|cx| {
                                        NotesView::new(tree.clone(), commit.clone(), queue, w, cx)
                                    })
                                });
                            w.focus(&focus, cx);
                            NotesView::open(view.clone(), w, cx);
                        })),
                ),
            )
            .child(detail.clone())
            .into_any_element()
    }
}

#[derive(Default, PartialEq, Eq)]
enum Load {
    #[default]
    Open,
    Compare,
    AfterWrite,
}

enum Feedback {
    Saved,
    Deleted,
    Failed(String),
}

pub(super) struct NotesView {
    tree: Worktree,
    commit: String,
    refresh: RefreshQueue,
    draft: Entity<EditorState>,
    external: Entity<EditorState>,
    base: Option<Arc<Notes>>,
    latest: Option<Notes>,
    load: Load,
    read: LatestGitRead,
    read_error: Option<String>,
    feedback: Option<Feedback>,
    conflict_focus: FocusHandle,
    close_focus: FocusHandle,
    open: bool,
    writing: bool,
}

impl NotesView {
    fn new(
        tree: Worktree,
        commit: String,
        refresh: RefreshQueue,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            tree,
            commit,
            refresh,
            draft: cx.new(|cx| EditorState::new(w, cx).soft_wrap(true)),
            external: cx.new(|cx| EditorState::new(w, cx).soft_wrap(true)),
            base: None,
            latest: None,
            load: Load::Open,
            read: LatestGitRead::default(),
            read_error: None,
            feedback: None,
            conflict_focus: cx.focus_handle().tab_stop(true),
            close_focus: cx.focus_handle(),
            open: false,
            writing: false,
        }
    }

    fn open(view: Entity<Self>, w: &mut Window, cx: &mut App) {
        let focus = view.update(cx, |this, cx| {
            this.open = true;
            if !this.writing {
                this.reload(w, cx);
            }
            this.draft.read(cx).focus_handle(cx)
        });
        w.open_dialog(cx, move |dialog, w, cx| {
            let closing = view.clone();
            dialog
                .title(message("notes"))
                .width(px(690.))
                .close_button(false)
                .overlay_closable(false)
                .on_ok(|_, _, _| false)
                .on_close(move |_, _, cx| {
                    closing.update(cx, |this, cx| {
                        this.open = false;
                        this.read.cancel();
                        cx.notify();
                    });
                })
                .child(view.clone())
                .footer(view.read(cx).footer(&view, w))
        });
        w.on_next_frame(move |w, cx| w.focus(&focus, cx));
    }

    fn reload(&mut self, w: &Window, cx: &mut Context<Self>) {
        self.read_error = None;
        let request = self.read.start();
        let flag = request.clone();
        let tree = self.tree.clone();
        let commit = self.commit.clone();
        let job = cx
            .background_executor()
            .spawn(async move { Notes::read(&tree, &commit, &flag) });
        cx.spawn_in(w, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if !this.read.finish(&request) {
                    return;
                }
                match result {
                    Ok(notes) => this.accept_read(notes, w, cx),
                    Err(error) => this.read_error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn accept_read(&mut self, notes: Notes, w: &mut Window, cx: &mut Context<Self>) {
        let draft = self.draft.read(cx).value();
        let edited = self
            .base
            .as_ref()
            .is_some_and(|base| draft.as_str() != base.text().unwrap_or_default());
        let compare = self.base.as_ref().is_some_and(|base| match self.load {
            Load::Open => edited && !base.same_version(&notes),
            Load::Compare => true,
            Load::AfterWrite => {
                base.reference() != notes.reference()
                    || notes.read_only().is_some()
                    || if matches!(self.feedback, Some(Feedback::Saved)) {
                        notes.text() != Some(draft.as_str())
                    } else {
                        notes.text().is_some()
                    }
            }
        });
        if compare {
            self.load = Load::Compare;
            self.external.update(cx, |editor, cx| {
                editor.set_value(notes.text().unwrap_or_default(), w, cx);
            });
            self.latest = Some(notes);
        } else {
            if !edited && draft.as_str() != notes.text().unwrap_or_default() {
                self.draft.update(cx, |editor, cx| {
                    editor.set_value(notes.text().unwrap_or_default(), w, cx);
                });
            }
            self.load = Load::Open;
            self.base = Some(Arc::new(notes));
        }
    }

    fn writable(&self) -> bool {
        !self.writing
            && !self.read.pending()
            && self.read_error.is_none()
            && self.load == Load::Open
            && self
                .base
                .as_ref()
                .is_some_and(|base| base.read_only().is_none())
    }

    fn confirm_delete(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(base) = self
            .base
            .clone()
            .filter(|base| self.writable() && base.text().is_some())
        else {
            return;
        };
        let scope = format!(
            "{}\n{}\n{}",
            dunce::simplified(&self.tree.root_path).display(),
            self.commit,
            base.reference().to_string_lossy()
        );
        let view = cx.weak_entity();
        confirm_target(
            w,
            cx,
            message("notes_delete"),
            scope.into(),
            move |w, cx| {
                let _ = view.update(cx, |this, cx| {
                    if this.open
                        && this.writable()
                        && this
                            .base
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &base))
                    {
                        this.write(base, None, w, cx);
                    }
                });
            },
        );
    }

    fn save(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.writable()
            && let Some(base) = self.base.clone()
        {
            self.write(base, Some(self.draft.read(cx).value()), w, cx);
        }
    }

    fn can_adopt_latest(&self) -> bool {
        self.load == Load::Compare
            && !self.read.pending()
            && self.read_error.is_none()
            && self
                .latest
                .as_ref()
                .is_some_and(|latest| latest.read_only().is_none())
    }

    fn adopt_latest(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.can_adopt_latest()
            && let Some(latest) = self.latest.take()
        {
            self.base = Some(Arc::new(latest));
            self.load = Load::Open;
            self.feedback = None;
            w.focus(&self.draft.read(cx).focus_handle(cx), cx);
            cx.notify();
        }
    }

    fn write(
        &mut self,
        base: Arc<Notes>,
        draft: Option<SharedString>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        w.focus(&self.draft.read(cx).focus_handle(cx), cx);
        self.writing = true;
        self.feedback = None;
        let refresh = self.refresh.clone();
        let delete = draft.is_none();
        let job = cx.background_executor().spawn(async move {
            base.apply(
                draft.as_deref().map_or(NoteEdit::Delete, NoteEdit::Save),
                &refresh,
            )
        });
        cx.spawn_in(w, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |this, w, cx| {
                this.writing = false;
                match result {
                    Ok(()) => {
                        this.load = Load::AfterWrite;
                        this.feedback = Some(if delete {
                            Feedback::Deleted
                        } else {
                            Feedback::Saved
                        });
                    }
                    Err(WriteError::Stale) => this.load = Load::Compare,
                    Err(error) => this.feedback = Some(Feedback::Failed(error.to_string())),
                }
                if this.open && this.load != Load::Open {
                    this.reload(w, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn editors(&self, narrow: bool, writable: bool) -> Div {
        let comparing = self.load == Load::Compare;
        let height = px(if comparing && narrow { 106. } else { 156. });
        let draft_label = message("notes_draft");
        div()
            .flex()
            .when(narrow, |row| row.flex_col())
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(Label::new(draft_label.clone()).font_weight(FontWeight::MEDIUM))
                    .child(
                        Editor::new(&self.draft)
                            .h(height)
                            .readonly(
                                !writable && (!comparing || self.writing || self.read.pending()),
                            )
                            .aria_label(draft_label),
                    ),
            )
            .when_some(self.latest.as_ref(), |row, latest| {
                let label = message("notes_latest");
                row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(Label::new(label.clone()).font_weight(FontWeight::MEDIUM))
                        .when_some(latest.read_only(), |body, reason| {
                            body.child(notes_status(
                                "notes-latest-read-only",
                                readonly_label(reason),
                            ))
                        })
                        .when(latest.text().is_some(), |body| {
                            body.child(
                                Editor::new(&self.external)
                                    .h(height)
                                    .readonly(true)
                                    .aria_label(label),
                            )
                        })
                        .when(
                            latest.text().is_none() && latest.read_only().is_none(),
                            |body| {
                                body.child(notes_status("notes-latest-missing", "notes_missing"))
                            },
                        ),
                )
            })
    }

    fn footer(&self, view: &Entity<Self>, w: &Window) -> impl IntoElement {
        let comparing = self.load == Load::Compare;
        let writable = self.writable();
        div()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_2()
            .when(!comparing, |row| {
                row.child(Self::footer_action(
                    Button::new("notes-delete")
                        .label(message("notes_delete"))
                        .disabled(
                            !writable
                                || self.base.as_ref().is_none_or(|base| base.text().is_none()),
                        ),
                    Self::confirm_delete,
                    view,
                    w,
                ))
            })
            .child(div().child(DialogClose::new().trigger(|button| {
                button
                    .label(message("files_close"))
                    .track_focus(&self.close_focus)
                    .on_action(|_: &Confirm, w, cx| w.dispatch_action(Box::new(Cancel), cx))
            })))
            .when(!comparing, |row| {
                row.child(Self::footer_action(
                    Button::new("notes-save")
                        .primary()
                        .label(message("notes_save"))
                        .disabled(!writable),
                    Self::save,
                    view,
                    w,
                ))
            })
            .when(self.latest.is_some(), |row| {
                row.child(Self::footer_action(
                    Button::new("notes-rebase-draft")
                        .primary()
                        .label(message("notes_rebase_draft"))
                        .disabled(!self.can_adopt_latest()),
                    Self::adopt_latest,
                    view,
                    w,
                ))
            })
    }

    fn footer_action(
        button: Button,
        activate: fn(&mut Self, &mut Window, &mut Context<Self>),
        view: &Entity<Self>,
        w: &Window,
    ) -> Button {
        // Enter dispatches the dialog's Confirm action before a button click.
        button
            .on_action(w.listener_for(view, move |this, _: &Confirm, w, cx| activate(this, w, cx)))
            .on_click(w.listener_for(view, move |this, _, w, cx| activate(this, w, cx)))
    }
}

impl Render for NotesView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let writable = self.writable();
        let reference = self
            .base
            .as_ref()
            .map(|base| base.reference().to_string_lossy().into_owned());
        let changed_reference = self.latest.as_ref().filter(|latest| {
            self.base
                .as_ref()
                .is_none_or(|base| base.reference() != latest.reference())
        });
        let progress = if self.writing {
            Some(message("notes_writing"))
        } else {
            self.read.pending().then(|| message("notes_reading"))
        };
        let status = match &self.feedback {
            Some(Feedback::Saved) => Some("notes_saved"),
            Some(Feedback::Deleted) => Some("notes_deleted"),
            _ => self.base.as_ref().and_then(|base| {
                base.read_only()
                    .map(readonly_label)
                    .or_else(|| match base.text() {
                        None => Some("notes_missing"),
                        Some("") => Some("notes_empty"),
                        _ => None,
                    })
            }),
        }
        .map(|key| (Role::Status, message(key)));
        div()
            .id("notes-body")
            .capture_action(|_: &IndentInline, w, cx| {
                w.focus_next(cx);
                cx.stop_propagation();
            })
            .capture_action(cx.listener(|this, _: &OutdentInline, w, cx| {
                if this.draft.read(cx).focus_handle(cx).is_focused(w) {
                    let previous = if this.load == Load::Compare {
                        &this.conflict_focus
                    } else {
                        &this.close_focus
                    };
                    w.focus(previous, cx);
                } else {
                    w.focus_prev(cx);
                }
                cx.stop_propagation();
            }))
            .max_h((w.viewport_size().height - px(150.)).clamp(px(150.), px(510.)))
            .overflow_y_scrollbar()
            .flex()
            .flex_col()
            .gap_2()
            .text_sm()
            .child(
                Label::new(
                    dunce::simplified(&self.tree.root_path)
                        .display()
                        .to_string(),
                )
                .text_color(cx.theme().muted_foreground),
            )
            .child(Label::new(self.commit.clone()).font_family(cx.theme().mono_font_family.clone()))
            .child(Label::new(reference.unwrap_or_default()).line_height(px(20.)))
            .when_some(changed_reference, |body, latest| {
                body.child(
                    Label::new(message("notes_latest"))
                        .secondary(latest.reference().to_string_lossy().into_owned()),
                )
            })
            .child(panel_feedback(progress, status))
            .when(self.load == Load::Compare, |body| {
                let warning = message("notes_conflict");
                body.child(
                    div()
                        .id("notes-conflict-notice")
                        .role(Role::Alert)
                        .aria_label(warning.clone())
                        .track_focus(&self.conflict_focus)
                        .border_2()
                        .border_color(transparent_black())
                        .rounded(cx.theme().radius)
                        .focus_visible(|style| style.border_color(cx.theme().ring))
                        .child(
                            Alert::warning("notes-conflict", warning)
                                .text_color(cx.theme().foreground)
                                .icon(
                                    Icon::new(IconName::TriangleAlert)
                                        .text_color(cx.theme().warning),
                                ),
                        ),
                )
            })
            .child(self.editors(w.viewport_size().width < px(620.), writable))
            .when_some(self.read_error.as_ref(), |body, error| {
                body.child(
                    Alert::error("notes-read-error", error.clone())
                        .title(message("notes_read_failed")),
                )
                .child(
                    Button::new("notes-retry")
                        .small()
                        .label(message("diff_retry"))
                        .on_click(cx.listener(|this, _, w, cx| this.reload(w, cx))),
                )
            })
            .when_some(
                self.feedback.as_ref().and_then(|feedback| match feedback {
                    Feedback::Failed(error) => Some(error),
                    _ => None,
                }),
                |body, error| {
                    body.child(
                        Alert::error("notes-write-error", error.clone())
                            .title(message("notes_write_failed")),
                    )
                },
            )
    }
}

fn readonly_label(reason: ReadOnly) -> &'static str {
    match reason {
        ReadOnly::InvalidReference => "notes_invalid_ref",
        ReadOnly::SymbolicReference => "notes_symbolic_ref",
        ReadOnly::NonCommitReference => "notes_non_commit_ref",
        ReadOnly::NonText => "notes_non_text",
    }
}

fn notes_status(id: &'static str, key: &'static str) -> impl IntoElement {
    let label = message(key);
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(label.clone())
        .child(Label::new(label))
}
