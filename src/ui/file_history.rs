use super::{Body, DiffView, Endpoint, FileChange, FileStatus, Request, literal, review_error};
use crate::git::{
    GitError,
    history::{self, BlameLine, Commit, CommitDetail, HistoryQuery},
};
use crate::ui::{
    author_avatar::AuthorAvatar,
    context_menu::{self, attach, copy_item, target_item},
    history::timestamp,
    message, panel_feedback,
};
use gpui_kit::{
    base::{Toolbar, ToolbarGroup},
    component::{
        ActiveTheme, Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        empty::Empty,
        label::Label,
        menu::PopupMenu,
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};
use rust_i18n::t;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const ROW_HEIGHT: f32 = 48.;

fn inspection_empty(key: &'static str) -> Empty {
    Empty::new()
        .flex_none()
        .items_start()
        .justify_start()
        .text_left()
        .p_0()
        .border_0()
        .child(Label::new(message(key)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Details,
    History,
    Blame,
}

impl Page {
    fn label(self) -> &'static str {
        match self {
            Self::Details => "inspect_details",
            Self::History => "inspect_history",
            Self::Blame => "inspect_blame",
        }
    }
}

enum Content {
    Loading,
    Details(CommitDetail),
    History(Vec<Commit>),
    Blame(Vec<BlameLine>),
    Message(&'static str),
    Error(String),
}

impl Content {
    fn commit_id(&self, index: usize) -> Option<&str> {
        match self {
            Self::History(rows) => rows.get(index).map(|commit| commit.id.as_str()),
            Self::Blame(rows) => rows.get(index).map(|line| line.commit_id.as_str()),
            _ => None,
        }
    }

    fn contains_commit(&self, id: &str) -> bool {
        match self {
            Self::History(rows) => rows.iter().any(|commit| commit.id == id),
            Self::Blame(rows) => rows.iter().any(|line| line.commit_id == id),
            _ => false,
        }
    }
}

pub(super) struct Inspection {
    page: Page,
    base: bool,
    version: Option<String>,
    path: Option<PathBuf>,
    content: Content,
    cancel: Arc<AtomicBool>,
    file: Option<FileChange>,
    from_file_menu: bool,
    back: FocusHandle,
    active_tab: FocusHandle,
    scroll: UniformListScrollHandle,
}

impl Drop for Inspection {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

fn source<'a>(
    end: &'a Endpoint,
    file: Option<&'a FileChange>,
    page: Page,
    base: bool,
) -> Option<(&'a str, Option<&'a Path>)> {
    let Endpoint::Revision(id) = end else {
        return None;
    };
    let id = id.to_str()?;
    if page == Page::Details {
        return Some((id, None));
    }
    let file = file?;
    let path = match (base, file.status) {
        (true, FileStatus::Added) | (false, FileStatus::Deleted) => return None,
        (true, _) => file.old_path.as_deref().unwrap_or(&file.path),
        (false, _) => &file.path,
    };
    Some((id, Some(path)))
}

impl DiffView {
    pub(super) fn open_file_history(
        &mut self,
        file: FileChange,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.inspect(Page::History, None, Some(file), w, cx);
    }

    pub(super) fn inspect_button(&self, cx: &Context<Self>) -> Button {
        Button::new("inspect-revision")
            .small()
            .ghost()
            .label(message("inspect_open"))
            .track_focus(&self.inspect_focus)
            .disabled(self.comparison.is_none() || matches!(self.body, Body::LoadingFiles))
            .on_click(cx.listener(|this, _, w, cx| this.inspect(Page::Details, None, None, w, cx)))
    }

    fn inspect(
        &mut self,
        page: Page,
        side: Option<bool>,
        menu_file: Option<FileChange>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cmp) = &self.comparison else { return };
        let (left, right) = cmp.endpoints();
        let from_file_menu = menu_file.is_some()
            || self
                .inspection
                .as_ref()
                .is_some_and(|state| state.from_file_menu);
        let inspected_file = menu_file.or_else(|| match &self.inspection {
            Some(state) => state.file.clone(),
            None => self.selected.and_then(|i| self.files.get(i)).cloned(),
        });
        let file = inspected_file.as_ref();
        let side = side.or_else(|| {
            let previous = self.inspection.as_ref()?;
            let preserve = matches!(self.request, Some(Request::Pair(..)))
                || (previous.page != Page::Details && page != Page::Details);
            let end = if previous.base { left } else { right };
            (preserve && source(end, file, page, previous.base).is_some()).then_some(previous.base)
        });
        let base = side.unwrap_or_else(|| {
            // A reversed single-commit comparison still describes the originally selected commit.
            if page == Page::Details
                && let Some(Request::Commit(id)) = &self.request
            {
                return matches!(left, Endpoint::Revision(r) if r == id);
            }
            source(right, file, page, false).is_none() && source(left, file, page, true).is_some()
        });
        let origin = source(if base { left } else { right }, file, page, base);
        let version = origin.map(|(id, _)| id.to_owned());
        let path = origin
            .and_then(|(_, path)| path)
            .or_else(|| {
                file.filter(|_| page != Page::Details)
                    .map(|f| f.path.as_path())
            })
            .map(Path::to_owned);
        let (back, active_tab) = match &self.inspection {
            Some(v) => (v.back.clone(), v.active_tab.clone()),
            None => (cx.focus_handle(), cx.focus_handle().tab_stop(true)),
        };
        w.focus(
            if self.inspection.is_none() {
                &back
            } else {
                &active_tab
            },
            cx,
        );
        let cancel = Arc::<AtomicBool>::default();
        self.inspection = Some(Inspection {
            page,
            base,
            version: version.clone(),
            path: path.clone(),
            content: if version.is_some() {
                Content::Loading
            } else if page != Page::Details && file.is_none() {
                Content::Message("inspect_select_file")
            } else if page != Page::Details {
                Content::Message("inspect_no_file_version")
            } else {
                Content::Message("inspect_unavailable")
            },
            cancel: cancel.clone(),
            file: inspected_file,
            from_file_menu,
            back,
            active_tab,
            scroll: UniformListScrollHandle::new(),
        });
        cx.notify();
        let Some(id) = version else { return };
        let tree = self.tree.clone();
        let flag = cancel.clone();
        let (send, receive) = async_channel::bounded(2);
        cx.background_executor()
            .spawn(async move {
                let read = || -> Result<Content, GitError> {
                    match page {
                        Page::Details => {
                            history::commit_detail(&tree, &id, &flag).map(Content::Details)
                        }
                        Page::Blame => history::blame(
                            &tree,
                            &id,
                            path.as_deref().expect("file revision"),
                            &flag,
                        )
                        .map(Content::Blame),
                        Page::History => {
                            HistoryQuery::for_file(
                                &tree,
                                &id,
                                path.as_deref().expect("file revision"),
                                0,
                            )?
                            .stream(128, &flag, |p| {
                                let _ = send.send_blocking(Content::History(p.commits));
                            })?;
                            Ok(Content::History(Vec::new()))
                        }
                    }
                };
                let result = read().unwrap_or_else(|error| Content::Error(error.to_string()));
                let _ = send.send(result).await;
            })
            .detach();
        cx.spawn(async move |view, cx| {
            while let Ok(update) = receive.recv().await {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                if view
                    .update(cx, |view, cx| {
                        let Some(active) = &mut view.inspection else {
                            return;
                        };
                        if !Arc::ptr_eq(&active.cancel, &cancel) {
                            return;
                        }
                        match (&mut active.content, update) {
                            (Content::History(all), Content::History(page)) => all.extend(page),
                            (_, update) => active.content = update,
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn back_to_diff(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.inspection.take() {
            if state.from_file_menu {
                self.focus_file_navigation(w, cx);
            } else {
                w.focus(&self.inspect_focus, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn inspection_pane(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let state = self.inspection.as_ref()?;
        let toolbar = Toolbar::new("inspect-toolbar")
            .aria_label(message("inspect_open"))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                Button::new("inspect-back")
                    .small()
                    .label(message("back"))
                    .track_focus(&state.back)
                    .on_click(cx.listener(|this, _, w, cx| this.back_to_diff(w, cx))),
            );
        let mut pages = ToolbarGroup::new("inspection-pages").flex_wrap().gap_1();
        for page in [Page::Details, Page::History, Page::Blame] {
            let selected = page == state.page;
            pages = pages.child(
                Button::new(page.label())
                    .small()
                    .ghost()
                    .label(message(page.label()))
                    .selected(selected)
                    .toggled(selected)
                    .when(selected, |button| button.track_focus(&state.active_tab))
                    .on_click(
                        cx.listener(move |this, _, w, cx| this.inspect(page, None, None, w, cx)),
                    ),
            );
        }
        let mut toolbar = toolbar.child(pages);
        let cmp = self.comparison.as_ref()?;
        let (left, right) = cmp.endpoints();
        let file = state.file.as_ref();
        let page = state.page;
        if (page != Page::Details || matches!(self.request, Some(Request::Pair(..))))
            && source(left, file, page, true).is_some()
            && source(right, file, page, false).is_some()
            && left != right
        {
            let mut sides = ToolbarGroup::new("inspection-versions")
                .label(message("diff_compare"))
                .flex_wrap()
                .gap_1();
            for (base, key) in [(true, "diff_base"), (false, "diff_target")] {
                sides = sides.child(
                    Button::new(key)
                        .small()
                        .ghost()
                        .label(message(key))
                        .selected(state.base == base)
                        .toggled(state.base == base)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.inspect(page, Some(base), None, w, cx)
                        })),
                );
            }
            toolbar = toolbar.child(sides);
        }
        let path = literal(self.tree.root_path.as_os_str());
        let mut pane = div()
            .id("inspect-pane")
            .role(Role::Region)
            .aria_label(message(page.label()))
            .size_full()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .bg(cx.theme().background)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
                if event.keystroke.key == "escape" {
                    this.back_to_diff(w, cx);
                    cx.stop_propagation();
                }
            }))
            .child(toolbar)
            .child(Label::new(format!(
                "{} · {path}",
                message("diff_repository")
            )));
        if let Some(id) = &state.version {
            pane = pane.child(Label::new(format!("{} · {id}", message("inspect_version"))));
        }
        if let Some(file) = &state.path {
            pane = pane.child(Label::new(format!(
                "{} · {}",
                message("history_path"),
                literal(file.as_os_str())
            )));
        }
        let body = match &state.content {
            Content::Loading => {
                panel_feedback(Some(message("inspect_loading")), None).into_any_element()
            }
            Content::Message(key) => inspection_empty(key).into_any_element(),
            Content::Error(error) => review_error(
                "inspect_failed",
                error,
                Button::new("inspect-retry")
                    .small()
                    .label(message("diff_retry"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        if let Some(s) = &this.inspection {
                            this.inspect(s.page, Some(s.base), None, w, cx);
                        }
                    })),
            ),
            Content::Details(d) => {
                let scroll = state.scroll.0.borrow().base_handle.clone();
                let parents = if d.commit.parents.is_empty() {
                    message("history_root").to_string()
                } else {
                    d.commit.parents.join("  ")
                };
                let card = div()
                    .id("inspect-commit")
                    .role(Role::Region)
                    .aria_label(message("inspect_message"))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .vertical_scrollbar(&scroll)
                    .focusable()
                    .tab_stop(true)
                    .focus_visible(|s| s.border_1().border_color(cx.theme().ring))
                    .on_key_down(cx.listener(move |_, e: &KeyDownEvent, window, cx| {
                        let offset = scroll.offset();
                        let page = scroll.bounds().size.height;
                        let bottom = -scroll.max_offset().y;
                        let y = match e.keystroke.key.as_str() {
                            "up" => offset.y + px(24.),
                            "down" => offset.y - px(24.),
                            "pageup" => offset.y + page,
                            "pagedown" => offset.y - page,
                            "home" => px(0.),
                            "end" => bottom,
                            _ => return,
                        };
                        scroll.set_offset(point(offset.x, y.clamp(bottom, px(0.))));
                        window.refresh();
                        cx.stop_propagation();
                    }))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(AuthorAvatar::new(d.commit.author.clone(), &d.email))
                            .child(Label::new(format!(
                                "{} · {} <{}>",
                                message("history_author"),
                                d.commit.author,
                                d.email
                            ))),
                    )
                    .child(Label::new(format!(
                        "{} · {}",
                        message("history_date"),
                        timestamp(d.commit.timestamp)
                    )))
                    .child(Label::new(format!(
                        "{} · {parents}",
                        message("history_parents")
                    )))
                    .child(Label::new(d.message.clone()));
                let id = d.commit.id.clone();
                let text = d.message.clone();
                attach(card, move |menu, _, _| {
                    menu.item(copy_item(message("menu_copy_commit"), id.clone()))
                        .item(copy_item(message("menu_copy_text"), text.clone()))
                })
                .into_any_element()
            }
            Content::History(rows) => self.inspection_rows(rows.len(), state, cx),
            Content::Blame(rows) => self.inspection_rows(rows.len(), state, cx),
        };
        Some(pane.child(body).into_any_element())
    }

    fn inspection_rows(&self, count: usize, state: &Inspection, cx: &Context<Self>) -> AnyElement {
        if count == 0 {
            return inspection_empty("inspect_empty").into_any_element();
        }
        let list = uniform_list(
            "inspect-items",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let Some(state) = &this.inspection else {
                    return Vec::new();
                };
                range
                    .filter_map(|i| {
                        let (author, email, main, meta, full) = match &state.content {
                            Content::History(rows) => {
                                let c = rows.get(i)?;
                                let meta = format!(
                                    "{} · {} · {}",
                                    c.author,
                                    timestamp(c.timestamp),
                                    &c.id[..9]
                                );
                                (
                                    &c.author,
                                    &c.author_email,
                                    c.subject.clone(),
                                    meta,
                                    format!(
                                        "{} · {} · {} · {}",
                                        c.subject,
                                        c.author,
                                        timestamp(c.timestamp),
                                        c.id
                                    ),
                                )
                            }
                            Content::Blame(rows) => {
                                let b = rows.get(i)?;
                                let label = |id: &str| {
                                    t!(
                                        "inspect_blame_row",
                                        line = b.line_number,
                                        author = &b.author,
                                        time = timestamp(b.timestamp),
                                        id = id,
                                        path = literal(b.original_path.as_os_str()),
                                        origin = b.original_line
                                    )
                                    .to_string()
                                };
                                let code = String::from_utf8_lossy(&b.content);
                                (
                                    &b.author,
                                    &b.author_email,
                                    format!("{}   {code}", b.line_number),
                                    label(&b.commit_id[..9]),
                                    format!("{} · {code}", label(&b.commit_id)),
                                )
                            }
                            _ => return None,
                        };
                        let row = div()
                            .id(("inspect-row", i))
                            .role(Role::Row)
                            .aria_row_index(i)
                            .aria_label(full.clone())
                            .h(px(ROW_HEIGHT))
                            .w_full()
                            .px_2()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(div().truncate().line_height(px(25.)).child(main))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .text_size(px(12.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(AuthorAvatar::new(author.clone(), email))
                                    .child(div().min_w_0().truncate().child(meta)),
                            )
                            .tooltip(move |w, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(full.clone())
                                    .build(w, cx)
                            });
                        let view = cx.entity().downgrade();
                        let id = state.content.commit_id(i)?.to_owned();
                        let version = state.cancel.clone();
                        Some(attach(row, move |menu, _, _| {
                            Self::inspection_menu(menu, view.clone(), id.clone(), version.clone())
                        }))
                    })
                    .collect()
            }),
        )
        .track_scroll(&state.scroll)
        .min_h_0()
        .flex_1();
        div()
            .id("inspect-list")
            .role(Role::Table)
            .aria_label(message(state.page.label()))
            .aria_row_count(count)
            .focusable()
            .tab_stop(true)
            .focus_visible(|s| s.border_1().border_color(cx.theme().ring))
            .relative()
            .flex()
            .flex_col()
            .min_h_0()
            .flex_1()
            .child(list)
            .vertical_scrollbar(&state.scroll)
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, w, cx| {
                let Some(s) = &this.inspection else { return };
                let top = ((-s.scroll.0.borrow().base_handle.offset().y) / px(ROW_HEIGHT)).round()
                    as usize;
                let page = (s.scroll.0.borrow().base_handle.bounds().size.height / px(ROW_HEIGHT))
                    .floor()
                    .max(1.) as usize;
                if context_menu::is_trigger(e) {
                    let Some(id) = s.content.commit_id(top) else {
                        return;
                    };
                    let id = id.to_owned();
                    let version = s.cancel.clone();
                    let view = cx.entity().downgrade();
                    let anchor = context_menu::list_anchor(&s.scroll, top);
                    cx.stop_propagation();
                    context_menu::show(w, cx, anchor, move |menu, _, _| {
                        Self::inspection_menu(menu, view, id, version)
                    });
                    return;
                }
                let next = match e.keystroke.key.as_str() {
                    "up" => top.saturating_sub(1),
                    "down" => top + 1,
                    "pageup" => top.saturating_sub(page),
                    "pagedown" => top + page,
                    "home" => 0,
                    "end" => count - 1,
                    _ => return,
                };
                s.scroll
                    .scroll_to_item_strict(next.min(count - 1), ScrollStrategy::Top);
                w.refresh();
                cx.stop_propagation();
            }))
            .into_any_element()
    }

    fn inspection_menu(
        menu: PopupMenu,
        view: WeakEntity<Self>,
        id: String,
        version: Arc<AtomicBool>,
    ) -> PopupMenu {
        let selected = id.clone();
        menu.item(target_item(
            message("path_preview_commit"),
            true,
            view,
            move |this, w, cx| {
                if this.inspection.as_ref().is_none_or(|state| {
                    !Arc::ptr_eq(&state.cancel, &version)
                        || !state.content.contains_commit(&selected)
                }) {
                    return false;
                }
                this.back_to_diff(w, cx);
                cx.emit(super::DiffEvent::OpenCommit(selected.clone()));
                true
            },
        ))
        .item(copy_item(message("menu_copy_commit"), id))
    }
}

#[cfg(test)]
mod tests {
    use super::{Endpoint, FileChange, FileStatus, Page, Path, source};

    #[test]
    fn file_actions_use_the_path_owned_by_the_selected_commit_side() {
        let revision = Endpoint::Revision("commit".into());
        let mut file = FileChange {
            old_path: Some("before/file".into()),
            path: "after/file".into(),
            status: FileStatus::Renamed,
        };
        for status in [FileStatus::Renamed, FileStatus::Copied] {
            file.status = status;
            for page in [Page::Blame, Page::History] {
                assert_eq!(
                    source(&revision, Some(&file), page, true),
                    Some(("commit", Some(Path::new("before/file"))))
                );
                assert_eq!(
                    source(&revision, Some(&file), page, false),
                    Some(("commit", Some(Path::new("after/file"))))
                );
            }
        }
        file.old_path = None;
        file.status = FileStatus::Deleted;
        assert_eq!(
            source(&revision, Some(&file), Page::History, true),
            Some(("commit", Some(file.path.as_path())))
        );
        assert!(source(&revision, Some(&file), Page::History, false).is_none());
        file.status = FileStatus::Added;
        assert!(source(&revision, Some(&file), Page::Blame, true).is_none());
        assert_eq!(
            source(&revision, Some(&file), Page::Blame, false),
            Some(("commit", Some(file.path.as_path())))
        );
        for end in [Endpoint::Index, Endpoint::Worktree] {
            assert!(source(&end, Some(&file), Page::Blame, false).is_none());
        }
        assert_eq!(
            source(&revision, None, Page::Details, false),
            Some(("commit", None))
        );
        assert!(source(&revision, None, Page::History, false).is_none());
    }
}
