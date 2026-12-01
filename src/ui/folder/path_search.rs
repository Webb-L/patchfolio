use super::*;
use crate::ui::context_menu::{attach, copy_item, target_item};
use crate::{
    git::{
        GitError,
        history::{PathPreview, PathSearchResult, preview_path, search_paths},
    },
    ui::diff::{
        LONG_LINE_BYTES, line_excerpt,
        syntax::{PreviewLine, preview},
    },
};
use gpui_kit::{
    base::Toolbar,
    component::{Disableable, h_flex, input::Input, label::Label, scroll::ScrollableElement},
};

struct Hit {
    owner: usize,
    result: PathSearchResult,
}

enum Preview {
    Text(Vec<PreviewLine>),
    Binary,
    TooLarge,
}

pub(super) struct PathSearch {
    pub(super) open: bool,
    input: Entity<InputState>,
    query: Option<Arc<AtomicBool>>,
    read: Option<Arc<AtomicBool>>,
    hits: Vec<Hit>,
    current: Option<usize>,
    preview: Option<Preview>,
    notice: Option<(&'static str, String)>,
    focus: FocusHandle,
}

impl Drop for PathSearch {
    fn drop(&mut self) {
        stop(&mut self.query);
        stop(&mut self.read);
    }
}

fn stop(request: &mut Option<Arc<AtomicBool>>) {
    if let Some(cancel) = request.take() {
        cancel.store(true, Ordering::Relaxed);
    }
}

impl PathSearch {
    pub(super) fn new(w: &mut Window, cx: &mut Context<FolderView>) -> Self {
        let input = cx.new(|cx| InputState::new(w, cx).placeholder(message("path_search_query")));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.search_path(cx);
            }
        })
        .detach();
        Self {
            open: false,
            input,
            query: None,
            read: None,
            hits: Vec::new(),
            current: None,
            preview: None,
            notice: None,
            focus: cx.focus_handle().tab_stop(true),
        }
    }
}

impl FolderView {
    pub(super) fn close_path_search(&mut self) {
        let search = &mut self.path_search;
        search.open = false;
        stop(&mut search.query);
        stop(&mut search.read);
        search.hits.clear();
        search.current = None;
        search.preview = None;
        search.notice = None;
    }

    fn search_path(&mut self, cx: &mut Context<Self>) {
        if !self.path_search.open {
            return;
        }
        let input = self.path_search.input.read(cx).value().trim().to_owned();
        let search = &mut self.path_search;
        stop(&mut search.query);
        stop(&mut search.read);
        search.hits.clear();
        search.current = None;
        search.preview = None;
        search.notice = None;
        if input.is_empty() {
            cx.notify();
            return;
        }
        let in_scope: Vec<_> = self
            .members
            .iter()
            .enumerate()
            .filter(|(i, member)| member.present && self.scope.is_none_or(|scope| scope == *i))
            .map(|(i, member)| (i, member.tree.clone()))
            .collect();
        let cancel = Arc::new(AtomicBool::new(false));
        search.query = Some(cancel.clone());
        let request = cancel.clone();
        let task = cx.background_executor().spawn(async move {
            let mut found = Vec::new();
            let mut problem = None;
            for (owner, tree) in in_scope {
                let limit = 100 - found.len();
                if limit == 0 || request.load(Ordering::Relaxed) {
                    break;
                }
                match search_paths(&tree, &input, limit, &request) {
                    Ok(hits) => found.extend(hits.into_iter().map(|result| Hit { owner, result })),
                    Err(GitError::Cancelled) => break,
                    Err(error) => problem = Some(format!("{}\n{error}", tree.root_path.display())),
                }
            }
            (found, problem)
        });
        cx.spawn(async move |view, cx| {
            let (hits, problem) = task.await;
            let _ = view.update(cx, |this, cx| {
                let search = &mut this.path_search;
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                search.query = None;
                search.notice = if let Some(text) = problem {
                    Some(("path_search_failed", text))
                } else if hits.is_empty() {
                    Some(("path_search_empty", String::new()))
                } else {
                    None
                };
                search.hits = hits;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open_path_result(&mut self, n: usize, w: &mut Window, cx: &mut Context<Self>) {
        let search = &mut self.path_search;
        let Some(hit) = search.hits.get(n) else {
            return;
        };
        let Some(member) = self.members.get(hit.owner).filter(|m| m.present) else {
            search.notice = Some(("path_search_failed", String::new()));
            cx.notify();
            return;
        };
        let result = hit.result.clone();
        let tree = member.tree.clone();
        stop(&mut search.read);
        search.current = Some(n);
        search.preview = None;
        search.notice = None;
        let cancel = Arc::new(AtomicBool::new(false));
        search.read = Some(cancel.clone());
        let request = cancel.clone();
        let task = cx.background_executor().spawn(async move {
            match preview_path(&tree, &result, &request)? {
                PathPreview::Text(text) => Ok(Preview::Text(
                    preview(&result.path, &text, &request).ok_or(GitError::Cancelled)?,
                )),
                PathPreview::Binary => Ok(Preview::Binary),
                PathPreview::TooLarge => Ok(Preview::TooLarge),
            }
        });
        cx.spawn_in(w, async move |view, cx| {
            let result: Result<Preview, GitError> = task.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let search = &mut this.path_search;
                search.read = None;
                match result {
                    Ok(preview) => {
                        search.preview = Some(preview);
                        w.focus(&search.focus, cx);
                    }
                    Err(error) => search.notice = Some(("path_search_failed", error.to_string())),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn path_search_button(&self, cx: &Context<Self>) -> Button {
        Button::new("path-search-toggle")
            .small()
            .ghost()
            .icon(assets::IconName::Files)
            .accessibility_label(message("path_search"))
            .tooltip(message("path_search"))
            .on_click(cx.listener(|this, _, w, cx| {
                this.path_search.open = true;
                this.path_search
                    .input
                    .update(cx, |input, cx| input.focus(w, cx));
                cx.notify();
            }))
    }

    pub(super) fn path_search_panel(&self, cx: &Context<Self>) -> AnyElement {
        let state = &self.path_search;
        let dismiss = cx.listener(|this, _: &ClickEvent, w, cx| {
            this.close_path_search();
            w.focus(&this.log_focus, cx);
            cx.notify();
        });
        let mut hits = div()
            .id("path-search-hits")
            .min_h_0()
            .min_w_0()
            .h(px((state.hits.len() * 28).min(160) as f32))
            .flex()
            .flex_col()
            .gap_1();
        for (i, hit) in state.hits.iter().enumerate() {
            let path = hit.result.path.display();
            let label = if self.scope.is_some() {
                path.to_string()
            } else {
                format!("{} · {path}", self.members[hit.owner].name)
            };
            let button = Button::new(("path-search-hit", i))
                .small()
                .ghost()
                .label(label.clone())
                .tooltip(label.clone())
                .accessibility_label(label)
                .toggled(state.current == Some(i))
                .on_click(cx.listener(move |this, _, w, cx| this.open_path_result(i, w, cx)));
            let captured = hit.result.clone();
            let tree = self.members[hit.owner].tree.clone();
            let view = cx.entity().downgrade();
            hits = hits.child(attach(button, move |menu, _, _| {
                let result = captured.clone();
                let tree = tree.clone();
                menu.item(target_item(
                    message("path_preview"),
                    true,
                    view.clone(),
                    move |this, w, cx| {
                        let Some(index) = this.path_search.hits.iter().position(|hit| {
                            hit.result == result
                                && this
                                    .members
                                    .get(hit.owner)
                                    .is_some_and(|m| m.present && m.tree == tree)
                        }) else {
                            return false;
                        };
                        this.open_path_result(index, w, cx);
                        true
                    },
                ))
                .item(copy_item(
                    message("menu_copy_path"),
                    captured.path.display().to_string(),
                ))
            }));
        }
        let body = match &state.preview {
            Some(Preview::Text(lines)) if !lines.is_empty() => {
                let dark = cx.theme().is_dark();
                uniform_list(
                    "path-preview-code",
                    lines.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let Some(Preview::Text(lines)) = &this.path_search.preview else {
                            return Vec::new();
                        };
                        range
                            .map(|index| {
                                let line = &lines[index];
                                let row = div()
                                    .id(("path-preview-line", index))
                                    .role(Role::ListItem)
                                    .aria_label(format!("{}  {}", index + 1, line.text))
                                    .h(px(21.))
                                    .flex()
                                    .gap_2()
                                    .px_2()
                                    .items_center()
                                    .overflow_hidden()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(
                                        div()
                                            .w(px(48.))
                                            .text_color(cx.theme().muted_foreground)
                                            .child((index + 1).to_string()),
                                    )
                                    .child(
                                        StyledText::new(line_excerpt(&line.text))
                                            .with_highlights(line.highlights(dark)),
                                    );
                                row.when(line.text.len() > LONG_LINE_BYTES, |row| {
                                    let text = line.text.clone();
                                    attach(row, move |menu, _, _| {
                                        menu.item(copy_item(
                                            message("menu_copy_text"),
                                            text.as_str(),
                                        ))
                                    })
                                })
                                .into_any_element()
                            })
                            .collect()
                    }),
                )
                .size_full()
                .into_any_element()
            }
            Some(Preview::Text(_)) => Label::new(message("path_preview_empty")).into_any_element(),
            Some(Preview::Binary) => Label::new(message("path_preview_binary")).into_any_element(),
            Some(Preview::TooLarge) => Label::new(message("path_preview_large")).into_any_element(),
            None => Empty.into_any_element(),
        };
        let current = state.current.and_then(|index| state.hits.get(index));
        let progress = if state.query.is_some() {
            Some(message("path_search_loading"))
        } else {
            state
                .read
                .is_some()
                .then(|| message("path_preview_loading"))
        };
        let notice = state.notice.as_ref().map(|(key, detail)| {
            let role = if *key == "path_search_failed" {
                Role::Alert
            } else {
                Role::Status
            };
            let summary = message(key);
            let text = if detail.is_empty() {
                summary
            } else {
                format!("{summary}\n{detail}").into()
            };
            (role, text)
        });
        div()
            .id("path-search")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_2()
            .p_3()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
                if event.keystroke.key == "escape" {
                    this.close_path_search();
                    w.focus(&this.log_focus, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                Toolbar::new("path-search-toolbar")
                    .aria_label(message("path_search"))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("path-search-back")
                            .small()
                            .ghost()
                            .label(message("back"))
                            .on_click(dismiss),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&state.input).aria_label(message("path_search_query")),
                        ),
                    )
                    .child(
                        Button::new("run-path-search")
                            .small()
                            .label(message("path_search"))
                            .on_click(cx.listener(|this, _, _, cx| this.search_path(cx))),
                    ),
            )
            .child(hits.overflow_y_scrollbar())
            .when_some(current, |d, hit| {
                let owner = hit.owner;
                let id = hit.result.commit_id.clone();
                let path = hit.result.path.display().to_string();
                d.child(
                    h_flex()
                        .flex_none()
                        .min_w_0()
                        .gap_2()
                        .child(
                            div()
                                .id("path-preview-title")
                                .flex_1()
                                .min_w_0()
                                .child(Label::new(path.clone()).truncate())
                                .tooltip(move |w, cx| Tooltip::new(path.clone()).build(w, cx)),
                        )
                        .child(
                            Button::new("path-preview-commit")
                                .small()
                                .ghost()
                                .flex_shrink_0()
                                .label(message("path_preview_commit"))
                                .disabled(state.read.is_some())
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.close_path_search();
                                    this.open_activity_commit(owner, id.clone(), w, cx);
                                })),
                        ),
                )
            })
            .child(
                div()
                    .id("path-preview")
                    .role(Role::List)
                    .aria_label(message("path_preview"))
                    .track_focus(&state.focus)
                    .flex_1()
                    .min_h(px(48.))
                    .child(body),
            )
            .child(panel_feedback(progress, notice))
            .into_any_element()
    }
}
