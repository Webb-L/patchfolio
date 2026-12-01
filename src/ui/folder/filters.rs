use super::*;
use gpui_kit::base::{Toolbar, ToolbarGroup};
use gpui_kit::component::{
    Selectable,
    calendar::Date,
    date_picker::{DatePicker, DatePickerState},
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
};
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Author,
    Dates,
    Path,
}
pub(super) struct QuickFilters {
    panel: Option<Panel>,
    pub(super) authors: BTreeSet<String>,
    dates: [Entity<DatePickerState>; 2],
    path: Entity<InputState>,
    author: Entity<InputState>,
    picked: Option<PathBuf>,
}
impl QuickFilters {
    pub(super) fn new(w: &mut Window, cx: &mut Context<FolderView>) -> Self {
        Self {
            panel: None,
            authors: BTreeSet::new(),
            dates: std::array::from_fn(|_| {
                cx.new(|cx| DatePickerState::new(w, cx).date_format("%Y-%m-%d"))
            }),
            author: cx.new(|cx| InputState::new(w, cx).placeholder(message("author_hint"))),
            path: cx.new(|cx| InputState::new(w, cx).placeholder(message("path_hint"))),
            picked: None,
        }
    }
    pub(super) fn close(&mut self) {
        self.panel = None;
    }
    pub(super) fn open(&self) -> bool {
        self.panel.is_some()
    }
}

impl FolderView {
    fn edit_scope(&mut self, panel: Panel, w: &mut Window, cx: &mut Context<Self>) {
        if self.filters.panel == Some(panel) {
            self.filters.panel = None;
        } else {
            self.filters.panel = Some(panel);
            match panel {
                Panel::Author => self
                    .filters
                    .author
                    .update(cx, |f, cx| f.set_value(self.filter.author.clone(), w, cx)),
                Panel::Dates => {
                    for (field, value) in self
                        .filters
                        .dates
                        .iter()
                        .zip([&self.filter.since, &self.filter.until])
                    {
                        let date = value.split_whitespace().next().and_then(|s| s.parse().ok());
                        field.update(cx, |d, cx| d.set_date(Date::Single(date), w, cx));
                    }
                }
                Panel::Path => {
                    self.filters.picked = self.filter.path.clone();
                    self.filters.path.update(cx, |field, cx| {
                        field.set_value(
                            self.filter
                                .path
                                .as_ref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default(),
                            w,
                            cx,
                        )
                    });
                }
            }
        }
        cx.notify();
    }
    pub(super) fn quick_buttons(&self, compact: bool, cx: &Context<Self>) -> ToolbarGroup {
        let owner = cx.entity().downgrade();
        let authors = &self.filters.authors;
        let current = &self.filter.author;
        let author_label = if current.is_empty() {
            message("history_author")
        } else {
            current.clone().into()
        };
        ToolbarGroup::new("history-quick-filters")
            .label(message("history_filters"))
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .child(
                Button::new("folder-author")
                    .small()
                    .ghost()
                    .icon(IconName::User)
                    .when(!compact, |b| b.label(author_label.clone()))
                    .accessibility_label(author_label)
                    .selected(!current.is_empty())
                    .dropdown_menu({
                        let authors = authors.clone();
                        let current = current.clone();
                        move |mut menu, _, _| {
                            for name in
                                std::iter::once(String::new()).chain(authors.iter().cloned())
                            {
                                let owner = owner.clone();
                                let label = if name.is_empty() {
                                    message("folder_all_authors").to_string()
                                } else {
                                    name.clone()
                                };
                                menu = menu.item(
                                    PopupMenuItem::new(label).checked(name == current).on_click(
                                        move |_, _, cx| {
                                            let _ = owner.update(cx, |v, cx| {
                                                v.filter.author = name.clone();
                                                v.reset_history(cx);
                                            });
                                        },
                                    ),
                                );
                            }
                            let owner = owner.clone();
                            menu.item(PopupMenuItem::new(message("folder_other_author")).on_click(
                                move |_, w, cx| {
                                    let _ = owner
                                        .update(cx, |v, cx| v.edit_scope(Panel::Author, w, cx));
                                },
                            ))
                            .max_h(px(280.))
                            .scrollable(true)
                        }
                    }),
            )
            .child(
                Button::new("folder-dates")
                    .small()
                    .ghost()
                    .icon(IconName::Calendar)
                    .when(!compact, |b| b.label(message("folder_date")))
                    .accessibility_label(message("folder_date"))
                    .selected(!self.filter.since.is_empty() || !self.filter.until.is_empty())
                    .on_click(cx.listener(|this, _, w, cx| this.edit_scope(Panel::Dates, w, cx))),
            )
            .child(
                Button::new("folder-path")
                    .small()
                    .ghost()
                    .icon(IconName::Folder)
                    .when(!compact, |b| b.label(message("folder_path")))
                    .accessibility_label(message("history_path"))
                    .selected(self.filter.path.is_some())
                    .on_click(cx.listener(|this, _, w, cx| this.edit_scope(Panel::Path, w, cx))),
            )
    }
    fn pick_path(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(message("browse_path")),
        });
        cx.spawn_in(w, async move |view, cx| {
            let result = prompt.await;
            let _ = view.update_in(cx, |this, w, cx| {
                if this.filters.panel != Some(Panel::Path) {
                    return;
                }
                match result {
                    Ok(Ok(Some(files))) => {
                        let relative = files.first().and_then(|p| {
                            this.members
                                .iter()
                                .filter(|m| m.present)
                                .filter_map(|m| {
                                    dunce::simplified(p)
                                        .strip_prefix(dunce::simplified(&m.tree.root_path))
                                        .ok()
                                })
                                .min_by_key(|p| p.components().count())
                        });
                        if let Some(path) = relative {
                            this.filters.picked = Some(path.to_owned());
                            this.filters
                                .path
                                .update(cx, |f, cx| f.set_value(path.display().to_string(), w, cx));
                        } else {
                            this.notice = Some(message("outside_repo").to_string());
                        }
                    }
                    Ok(Ok(None)) => (),
                    _ => this.notice = Some(message("picker_failed").to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn filter_controls(&self, cx: &Context<Self>) -> Toolbar {
        let mut row = Toolbar::new("history-filter-controls")
            .aria_label(message("history_filters"))
            .disabled(true)
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .bg(cx.theme().muted);
        match self.filters.panel {
            Some(Panel::Author) => {
                row = row.child(
                    div().w(px(250.)).child(
                        Input::new(&self.filters.author)
                            .cleanable(true)
                            .aria_label(message("history_author")),
                    ),
                );
            }
            Some(Panel::Dates) => {
                for (i, field) in self.filters.dates.iter().enumerate() {
                    let label = message(if i == 0 { "since_hint" } else { "until_hint" });
                    row = row.child(
                        div()
                            .id(("folder-date", i))
                            .role(Role::Group)
                            .aria_label(label.clone())
                            .w(px(152.))
                            .child(DatePicker::new(field).cleanable(true).placeholder(label)),
                    );
                }
            }
            Some(Panel::Path) => {
                row = row
                    .child(
                        div().min_w(px(135.)).max_w(px(350.)).flex_1().child(
                            Input::new(&self.filters.path)
                                .cleanable(true)
                                .aria_label(message("history_path")),
                        ),
                    )
                    .child(
                        Button::new("browse-folder-log-path")
                            .small()
                            .icon(IconName::FolderOpen)
                            .label(message("browse_path"))
                            .on_click(cx.listener(|this, _, w, cx| this.pick_path(w, cx))),
                    );
            }
            None => return row,
        }
        row.child(
            Button::new("apply-folder-filter")
                .small()
                .primary()
                .label(message("history_apply"))
                .on_click(cx.listener(|this, _, _, cx| {
                    match this.filters.panel {
                        Some(Panel::Author) => {
                            this.filter.author = this.filters.author.read(cx).value().to_string()
                        }
                        Some(Panel::Dates) => {
                            let [a, b] = this
                                .filters
                                .dates
                                .each_ref()
                                .map(|e| e.read(cx).date().start());
                            if matches!((a,b),(Some(a),Some(b)) if a>b) {
                                this.notice = Some(message("invalid_dates").to_string());
                                cx.notify();
                                return;
                            }
                            this.filter.since =
                                a.map(|d| format!("{d} 00:00:00")).unwrap_or_default();
                            this.filter.until =
                                b.map(|d| format!("{d} 23:59:59")).unwrap_or_default();
                        }
                        Some(Panel::Path) => {
                            let s = this.filters.path.read(cx).value();
                            let path = this
                                .filters
                                .picked
                                .as_ref()
                                .filter(|p| p.to_string_lossy() == s.as_str())
                                .cloned()
                                .or_else(|| (!s.is_empty()).then(|| PathBuf::from(s.as_str())));
                            if path.as_ref().is_some_and(|p| {
                                p.components().any(|c| {
                                    !matches!(
                                        c,
                                        std::path::Component::Normal(_)
                                            | std::path::Component::CurDir
                                    )
                                })
                            }) {
                                this.notice = Some(message("outside_repo").to_string());
                                cx.notify();
                                return;
                            }
                            this.filter.path = path;
                        }
                        None => return,
                    }
                    this.filters.panel = None;
                    this.notice = None;
                    this.reset_history(cx);
                })),
        )
    }
}
