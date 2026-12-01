use super::*;
use crate::files::IgnoreCheck;
use gpui_kit::component::{checkbox::Checkbox, scroll::ScrollableElement};

#[derive(Default)]
pub(super) struct IgnorePage {
    target: Option<Entity<InputState>>,
    directory: bool,
    expanded: bool,
    revision: u64,
    testing: bool,
    result: Option<Result<IgnoreCheck, String>>,
}

impl IgnorePage {
    pub(super) fn expanded(&self) -> bool {
        self.expanded
    }

    pub(super) fn edited(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.testing = false;
        self.result = None;
    }

    pub(super) fn invalidate(&mut self) {
        self.edited();
        self.expanded = false;
    }
}

pub(super) fn is_ignore_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(name, ".gitignore" | ".ignore" | ".dockerignore"))
}

impl FolderView {
    fn open_ignore(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.files.ignore.target.is_none() {
            let input =
                cx.new(|cx| InputState::new(w, cx).placeholder(message("files_ignore_target")));
            cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => this.test_ignore(cx),
                InputEvent::Change => {
                    this.files.ignore.edited();
                    cx.notify();
                }
                _ => {}
            })
            .detach();
            self.files.ignore.target = Some(input);
        }
        self.files.ignore.expanded = !self.files.ignore.expanded;
        if self.files.ignore.expanded
            && let Some(input) = &self.files.ignore.target
        {
            input.update(cx, |input, cx| input.focus(w, cx));
        }
        cx.notify();
    }

    pub(super) fn test_ignore(&mut self, cx: &mut Context<Self>) {
        let Some((scope, doc)) = self
            .files
            .scope
            .clone()
            .zip(self.files.document.as_ref())
            .filter(|(_, doc)| {
                doc.generation == self.files.generation && is_ignore_file(&doc.path)
            })
        else {
            return;
        };
        let Some(input) = &self.files.ignore.target else {
            return;
        };
        let target = PathBuf::from(input.read(cx).value().to_string());
        if target.as_os_str().is_empty() {
            return;
        }
        let draft = self.files.editor().read(cx).value().to_string();
        let rule = doc.path.clone();
        let directory = self.files.ignore.directory;
        self.files.ignore.edited();
        self.files.ignore.testing = true;
        let revision = self.files.ignore.revision;
        let generation = self.files.generation;
        let task = cx.background_executor().spawn(async move {
            scope
                .test_ignore(&rule, &draft, &target, directory)
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                if this.files.generation == generation && this.files.ignore.revision == revision {
                    this.files.ignore.testing = false;
                    this.files.ignore.result = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn ignore_panel(&self, w: &Window, cx: &Context<Self>) -> impl IntoElement {
        let state = &self.files.ignore;
        let height = (w.viewport_size().height - px(352.)).clamp(px(40.), px(145.));
        let toolbar = Toolbar::new("files-ignore-controls")
            .aria_label(message("files_ignore_test"))
            .flex()
            .items_center()
            .gap_1()
            .child(
                Button::new("files-ignore-toggle")
                    .ghost()
                    .small()
                    .icon(assets::IconName::ListFilter)
                    .when(!state.expanded, |button| {
                        button.label(message("files_ignore_test"))
                    })
                    .when(state.expanded, |button| {
                        button
                            .accessibility_label(message("files_close"))
                            .tooltip(message("files_close"))
                    })
                    .aria_expanded(state.expanded)
                    .on_click(cx.listener(|this, _, w, cx| this.open_ignore(w, cx))),
            )
            .when_some(
                state.target.as_ref().filter(|_| state.expanded),
                |bar, input| {
                    bar.child(
                        div().flex_1().min_w_0().child(
                            Input::new(input)
                                .small()
                                .aria_label(message("files_ignore_target")),
                        ),
                    )
                    .child(
                        Checkbox::new("files-ignore-directory")
                            .small()
                            .label(message("files_folder"))
                            .checked(state.directory)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.files.ignore.directory = *checked;
                                this.test_ignore(cx);
                            })),
                    )
                    .child(
                        Button::new("files-ignore-match")
                            .small()
                            .label(message("files_ignore_test"))
                            .primary()
                            .disabled(state.testing)
                            .on_click(cx.listener(|this, _, _, cx| this.test_ignore(cx))),
                    )
                },
            );
        div()
            .id("files-ignore-panel")
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .gap_1()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(toolbar)
            .when(state.expanded, |d| {
                let results = div()
                    .id("files-ignore-result")
                    .flex_none()
                    .h(height)
                    .when(state.testing, |d| {
                        d.child(panel_feedback(Some(message("files_busy")), None))
                    })
                    .when_some(state.result.as_ref(), |d, result| {
                        let body = match result {
                            Ok(check) => {
                                let current_rule =
                                    self.files.document.as_ref().map(|doc| doc.path.as_path());
                                let status = check.matched.as_ref().map_or_else(
                                    || message("files_ignore_unmatched"),
                                    |matched| {
                                        message(if matched.ignored {
                                            "files_ignore_ignored"
                                        } else {
                                            "files_ignore_included"
                                        })
                                    },
                                );
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(Label::new(status).font_weight(FontWeight::SEMIBOLD))
                                    .child(
                                        Label::new(path_label(&check.context))
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .when(check.tracked == Some(true), |d| {
                                        d.child(Label::new(message("files_ignore_tracked")))
                                    })
                                    .when_some(check.matched.as_ref(), |d, matched| {
                                        let label = format!(
                                            "{}:{} · {}",
                                            path_label(&matched.source),
                                            matched.line,
                                            matched.pattern
                                        );
                                        let line = matched.line;
                                        if self.same_ignore_source(&matched.source, current_rule) {
                                            d.child(
                                                Button::new("files-ignore-rule")
                                                    .small()
                                                    .ghost()
                                                    .label(label)
                                                    .on_click(cx.listener(
                                                        move |this, _, w, cx| {
                                                            this.ignore_line(line, w, cx)
                                                        },
                                                    )),
                                            )
                                        } else {
                                            d.child(Label::new(label))
                                        }
                                    })
                                    .children(check.diagnostics.iter().enumerate().map(
                                        |(index, detail)| {
                                            let label = format!(
                                                "{}:{} · {}",
                                                path_label(&detail.source),
                                                detail.line,
                                                detail.message
                                            );
                                            let line = detail.line;
                                            if self.same_ignore_source(&detail.source, current_rule)
                                            {
                                                Button::new(("files-ignore-diagnostic", index))
                                                    .small()
                                                    .ghost()
                                                    .label(label)
                                                    .on_click(cx.listener(move |this, _, w, cx| {
                                                        this.ignore_line(line, w, cx)
                                                    }))
                                                    .into_any_element()
                                            } else {
                                                Label::new(label)
                                                    .id(("files-ignore-diagnostic", index))
                                                    .into_any_element()
                                            }
                                        },
                                    ))
                                    .into_any_element()
                            }
                            Err(error) => Label::new(failed(error)).into_any_element(),
                        };
                        d.role(if result.is_ok() {
                            Role::Status
                        } else {
                            Role::Alert
                        })
                        .child(body)
                    })
                    .overflow_y_scrollbar();
                d.child(results)
            })
    }

    fn same_ignore_source(&self, source: &Path, relative: Option<&Path>) -> bool {
        relative.is_some_and(|relative| {
            source == relative
                || self
                    .files
                    .scope
                    .as_ref()
                    .is_some_and(|scope| source == scope.root().join(relative))
        })
    }

    fn ignore_line(&mut self, line: usize, w: &mut Window, cx: &mut Context<Self>) {
        self.files.editor().update(cx, |editor, cx| {
            editor.set_cursor_position(Position::new(line.saturating_sub(1) as u32, 0), w, cx);
            editor.focus(w, cx);
        });
    }
}
