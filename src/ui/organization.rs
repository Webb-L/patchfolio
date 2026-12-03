use super::{
    Page, Workspace,
    context_menu::{attach, confirm_target, copy_item, target_item},
    heading, message, panel_feedback,
};
use crate::git::{
    GitError,
    changes::{ChangeList, Side},
    refs::{RefAction, RefState},
    repository::{RefreshBatch, RefreshQueue, Worktree, WorktreeAction, WorktreeState, WriteError},
    saved_changes::{SavedAction, SavedChanges},
};
use gpui_kit::{
    base::Toolbar,
    component::{
        ActiveTheme, Disableable, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        form::Field,
        group_box::GroupBox,
        input::{Input, InputEvent, InputState},
        label::Label,
        menu::PopupMenuItem,
        scroll::ScrollableElement,
        spinner::Spinner,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

mod archive;
mod bundle;
mod maintenance;

pub(super) struct OpenOrganization {
    pub tree: Worktree,
    pub paths: BTreeSet<PathBuf>,
}

struct Snapshot {
    refs: RefState,
    worktrees: WorktreeState,
    saved: SavedChanges,
    paths: BTreeSet<PathBuf>,
}

impl Snapshot {
    fn read(tree: &Worktree) -> Result<Self, GitError> {
        let changes = ChangeList::read(tree, &AtomicBool::new(false))?;
        let paths = [Side::Staged, Side::Unstaged]
            .into_iter()
            .flat_map(|side| changes.files(side))
            .map(|change| change.file().path.clone())
            .collect();
        Ok(Self {
            refs: RefState::read(tree)?,
            worktrees: WorktreeState::read(tree)?,
            saved: SavedChanges::read(tree)?,
            paths,
        })
    }
}

enum Action {
    Ref(RefAction),
    Worktree(WorktreeAction),
    Saved(SavedAction),
}

pub(super) struct Organization {
    tree: Worktree,
    queue: RefreshQueue,
    snapshot: Option<Arc<Snapshot>>,
    selected: BTreeSet<PathBuf>,
    name: Entity<InputState>,
    tag: Entity<InputState>,
    target: Entity<InputState>,
    destination: Entity<InputState>,
    branch: Entity<InputState>,
    bundle: bundle::BundleControls,
    loading: bool,
    load_error: Option<String>,
    running: bool,
    notice: Option<Result<String, String>>,
}

impl Workspace {
    pub(super) fn organize_repository(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.active_folder() else {
            return;
        };
        if let Some(tree) = folder.read(cx).action_target() {
            let request = folder.read(cx).organization_request(tree);
            self.open_organization(&request, w, cx);
        } else {
            self.organizing_target = true;
            self.show(Page::ActionTarget, w, cx);
        }
    }

    pub(super) fn open_organization(
        &mut self,
        request: &OpenOrganization,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.page_busy(cx) {
            return;
        }
        let view = cx.new(|cx| Organization::new(request, self.refresh.clone(), w, cx));
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        self.organization = Some(view);
        self.show(Page::Organization, w, cx);
    }
}

impl Organization {
    fn snapshot_current(&self, expected: &Arc<Snapshot>) -> bool {
        !self.running
            && !self.loading
            && self.load_error.is_none()
            && self
                .snapshot
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, expected))
    }

    fn menu_action(
        label: &'static str,
        enabled: bool,
        confirm: bool,
        view: WeakEntity<Self>,
        snapshot: Arc<Snapshot>,
        build: impl Fn() -> (Action, String) + 'static,
    ) -> PopupMenuItem {
        target_item(message(label), enabled, view, move |this, w, cx| {
            if !this.snapshot_current(&snapshot) {
                return false;
            }
            let (action, detail) = build();
            if confirm {
                this.confirm(label, action, detail, w, cx);
            } else {
                this.run(action, detail, cx);
            }
            true
        })
    }

    fn choose_saved_list(&mut self, name: &str, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(model) = &self.snapshot else {
            return false;
        };
        let Some(list) = model.saved.lists.iter().find(|list| list.name == name) else {
            return false;
        };
        self.selected = list
            .paths
            .iter()
            .filter(|path| model.paths.contains(*path))
            .cloned()
            .collect();
        self.name
            .update(cx, |input, cx| input.set_value(name.to_owned(), w, cx));
        cx.notify();
        true
    }

    fn new(
        request: &OpenOrganization,
        queue: RefreshQueue,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            tree: request.tree.clone(),
            queue,
            snapshot: None,
            selected: request.paths.clone(),
            name: cx.new(|cx| InputState::new(w, cx)),
            tag: cx.new(|cx| InputState::new(w, cx)),
            target: cx.new(|cx| InputState::new(w, cx)),
            destination: cx.new(|cx| InputState::new(w, cx)),
            branch: cx.new(|cx| InputState::new(w, cx)),
            bundle: bundle::BundleControls::new(w, cx),
            loading: false,
            load_error: None,
            running: false,
            notice: None,
        };
        for input in [
            &this.name,
            &this.tag,
            &this.target,
            &this.destination,
            &this.branch,
        ] {
            cx.subscribe(input, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
        }
        this.reload(cx);
        this
    }

    pub(super) fn running(&self) -> bool {
        self.running
    }

    pub(super) fn refresh(&mut self, batch: &RefreshBatch, cx: &mut Context<Self>) {
        if batch.worktrees.contains(&self.tree)
            || batch.repositories.contains(&self.tree.common_git_dir)
        {
            self.reload(cx);
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.running || self.loading {
            return;
        }
        self.loading = true;
        let tree = self.tree.clone();
        let task = cx
            .background_executor()
            .spawn(async move { Snapshot::read(&tree) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(snapshot) => {
                        this.load_error = None;
                        this.selected.retain(|path| snapshot.paths.contains(path));
                        this.snapshot = Some(Arc::new(snapshot));
                    }
                    Err(error) => {
                        this.load_error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn run(&mut self, action: Action, detail: String, cx: &mut Context<Self>) {
        if self.running || self.loading || self.load_error.is_some() {
            return;
        }
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        let queue = self.queue.clone();
        self.running = true;
        self.notice = None;
        let task = cx.background_executor().spawn(async move {
            match action {
                Action::Ref(action) => snapshot.refs.apply(&action, &queue, |_| {}),
                Action::Worktree(action) => snapshot.worktrees.apply(&action, &queue, |_| {}),
                Action::Saved(action) => snapshot.saved.apply(action, &queue),
            }
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.running = false;
                this.notice = Some(match result {
                    Ok(()) => Ok(detail),
                    Err(WriteError::Stale) => Err(message("changes_stale").to_string()),
                    Err(error) => Err(format!("{detail}\n{error}")),
                });
                this.reload(cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm(
        &self,
        key: &'static str,
        action: Action,
        target: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        let view = cx.entity().downgrade();
        let scope = format!("{}\n{target}", self.tree.root_path.display());
        confirm_target(w, cx, message(key), scope.into(), move |_, cx| {
            let _ = view.update(cx, |this, cx| {
                if this.snapshot_current(&snapshot) {
                    this.run(action, target, cx);
                } else {
                    this.notice = Some(Err(message("menu_stale").to_string()));
                    cx.notify();
                }
            });
        });
    }

    fn patch(&mut self, export: bool, w: &mut Window, cx: &mut Context<Self>) {
        let root = self.tree.root_path.clone();
        let picker = if export {
            let pick = cx.prompt_for_new_path(&root, Some("changes.patch"));
            cx.spawn(async move |_, _| {
                pick.await
                    .map_err(|error| error.to_string())
                    .and_then(|result| result.map_err(|error| error.to_string()))
            })
        } else {
            let pick = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(message("organize_import")),
            });
            cx.spawn(async move |_, _| {
                pick.await
                    .map_err(|error| error.to_string())
                    .and_then(|result| result.map_err(|error| error.to_string()))
                    .map(|paths| paths.and_then(|paths| paths.into_iter().next()))
            })
        };
        self.running = true;
        cx.spawn_in(w, async move |view, cx| {
            let result = picker.await;
            let _ = view.update(cx, |this, cx| {
                this.running = false;
                match result {
                    Ok(Some(path)) => {
                        let detail = path.display().to_string();
                        let action = if export {
                            SavedAction::ExportPatch {
                                path,
                                paths: this.paths(),
                            }
                        } else {
                            SavedAction::ImportPatch(path)
                        };
                        this.run(Action::Saved(action), detail, cx);
                    }
                    Ok(None) => cx.notify(),
                    Err(error) => {
                        this.notice = Some(Err(error));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn paths(&self) -> Vec<PathBuf> {
        self.selected.iter().cloned().collect()
    }

    fn paths_label(&self) -> String {
        if self.selected.is_empty() {
            message("organize_all_paths").to_string()
        } else {
            path_lines(&self.paths())
        }
    }

    fn field(&self, input: &Entity<InputState>, key: &'static str) -> impl IntoElement {
        div().id(key).min_w(px(180.)).flex_1().child(
            Field::new()
                .label_fn(move |_, _| {
                    Label::new(message(key))
                        .id(key)
                        .text_size(px(13.))
                        .font_weight(FontWeight::NORMAL)
                })
                .child(
                    Input::new(input)
                        .accessibility_id(key)
                        .aria_label(message(key)),
                ),
        )
    }
}

fn path_lines(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn button(id: impl Into<ElementId>, key: &'static str) -> Button {
    Button::new(id).outline().label(message(key))
}

fn section(id: &'static str, key: &'static str, cx: &App) -> GroupBox {
    GroupBox::new()
        .id(key)
        .gap_2()
        .pt_3()
        .border_t_1()
        .border_color(cx.theme().border)
        .title(heading(id, key))
        .title_style(div().text_color(cx.theme().foreground).style().clone())
        .content_style(
            div()
                .gap_2()
                .text_color(cx.theme().foreground)
                .style()
                .clone(),
        )
}

fn row() -> Div {
    div().flex().flex_wrap().gap_2().items_center()
}

fn operation_feedback(
    id: &'static str,
    role: Role,
    text: SharedString,
    pending: bool,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let (background, icon, color) = if role == Role::Alert {
        (
            theme.danger_foreground.opacity(0.09),
            IconName::TriangleAlert,
            theme.danger_foreground,
        )
    } else {
        (theme.muted, IconName::Info, theme.muted_foreground)
    };
    div()
        .id(id)
        .role(role)
        .aria_label(text.clone())
        .w_full()
        .min_w_0()
        .flex()
        .items_start()
        .gap_2()
        .rounded_md()
        .bg(background)
        .px_3()
        .py_2()
        .child(div().flex_shrink_0().child(if pending {
            Spinner::new().small().into_any_element()
        } else {
            Icon::new(icon).small().text_color(color).into_any_element()
        }))
        .child(Label::new(text).min_w_0().text_size(px(13.)))
}

impl Render for Organization {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.loading || self.running;
        let blocked = busy || self.load_error.is_some();
        let notice = if let Some(error) = &self.load_error {
            Some((
                Role::Alert,
                format!("{}\n{error}", message("organize_failed")).into(),
            ))
        } else {
            self.notice.as_ref().map(|notice| match notice {
                Ok(detail) => (
                    Role::Status,
                    format!("{}\n{detail}", message("organize_done")).into(),
                ),
                Err(detail) => (
                    Role::Alert,
                    format!("{}\n{detail}", message("organize_failed")).into(),
                ),
            })
        };
        let column = || div().w_full().max_w(px(1040.)).mx_auto().px_4();
        let path: SharedString = dunce::simplified(&self.tree.root_path)
            .display()
            .to_string()
            .into();
        let header = div()
            .flex_shrink_0()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(
                column()
                    .flex()
                    .items_center()
                    .gap_4()
                    .py_3()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(heading("organize-title", "organize"))
                            .child(
                                div()
                                    .id("organize-worktree-context")
                                    .min_w_0()
                                    .tooltip({
                                        let path = path.clone();
                                        move |w, cx| Tooltip::new(path.clone()).build(w, cx)
                                    })
                                    .child(
                                        Label::new(path)
                                            .text_color(cx.theme().muted_foreground)
                                            .text_size(px(12.))
                                            .truncate(),
                                    ),
                            ),
                    )
                    .child(
                        button("organize-reload", "refresh")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            );
        let footer = panel_feedback(busy.then(|| message("organize_busy")), notice)
            .w_full()
            .max_w(px(1040.))
            .mx_auto()
            .px_4();
        let page = div().size_full().min_h_0().flex().flex_col().child(header);
        let body = div().id("organize").flex_1().min_h_0();
        let content = column()
            .id("organize-content")
            .flex()
            .flex_col()
            .gap_5()
            .py_4()
            .child(
                section("organize-exchange", "organize_exchange", cx)
                    .child(
                        row()
                            .child(self.archive_button(w, cx))
                            .child(self.maintenance_button(w, cx)),
                    )
                    .child(self.bundle_controls(cx)),
            );
        let Some(model) = &self.snapshot else {
            return page
                .child(body.child(content).overflow_y_scrollbar())
                .child(footer);
        };

        let files = section("organize-files", "organize_files", cx).child(
            Label::new(message("organize_selection_help")).text_color(cx.theme().muted_foreground),
        );
        let mut changed_paths = div()
            .id("organize-changed-paths")
            .flex()
            .flex_col()
            .max_h(px(160.))
            .p_1();
        for path in &model.paths {
            let label: SharedString = path.display().to_string().into();
            let path = path.clone();
            changed_paths = changed_paths.child(
                Checkbox::new(ElementId::Path(path.clone().into()))
                    .small()
                    .w_full()
                    .min_w_0()
                    .min_h(px(32.))
                    .items_center()
                    .px_2()
                    .py_1()
                    .accessibility_label(label.clone())
                    .tooltip(label.clone())
                    .child(Label::new(label).min_w_0().truncate())
                    .checked(self.selected.contains(&path))
                    .disabled(blocked)
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        if *checked {
                            this.selected.insert(path.clone());
                        } else {
                            this.selected.remove(&path);
                        }
                        cx.notify();
                    })),
            );
        }
        let name = self.name.read(cx).value();
        let saved = section("organize-saved", "organize_saved", cx)
            .child(self.field(&self.name, "organize_name"))
            .child(
                Toolbar::new("organize-saved-actions")
                    .aria_label(message("organize_saved"))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        button("organize-stash", "organize_stash")
                            .disabled(blocked || model.paths.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run(
                                    Action::Saved(SavedAction::SaveStash {
                                        name: this.name.read(cx).value().to_string(),
                                        paths: Vec::new(),
                                    }),
                                    message("organize_all_paths").to_string(),
                                    cx,
                                );
                            })),
                    )
                    .child(
                        button("organize-shelf", "organize_shelf")
                            .disabled(blocked || self.selected.is_empty() || name.trim().is_empty())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run(
                                    Action::Saved(SavedAction::SaveShelf {
                                        name: this.name.read(cx).value().to_string(),
                                        paths: this.paths(),
                                    }),
                                    this.paths_label(),
                                    cx,
                                );
                            })),
                    )
                    .child(
                        button("organize-list", "organize_list")
                            .disabled(blocked || name.trim().is_empty())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run(
                                    Action::Saved(SavedAction::SaveList {
                                        name: this.name.read(cx).value().to_string(),
                                        paths: this.paths(),
                                    }),
                                    this.paths_label(),
                                    cx,
                                );
                            })),
                    )
                    .child(
                        button("organize-import", "organize_import")
                            .disabled(blocked)
                            .on_click(cx.listener(|this, _, w, cx| this.patch(false, w, cx))),
                    )
                    .child(
                        button("organize-export", "organize_export")
                            .disabled(blocked || model.paths.is_empty())
                            .on_click(cx.listener(|this, _, w, cx| this.patch(true, w, cx))),
                    ),
            );

        let mut saved = saved;
        for stash in &model.saved.stashes {
            let id = stash.index;
            let label = format!("stash@{{{id}}} · {}", stash.label);
            let apply_label = label.clone();
            let pop_label = label.clone();
            let drop_label = label.clone();
            let entry = row()
                .child(Label::new(label.clone()).id(("organize-stash-label", id)))
                .child(
                    button(("organize-stash-apply", id), "organize_stash_apply")
                        .disabled(blocked)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.run(
                                Action::Saved(SavedAction::ApplyStash(id)),
                                apply_label.clone(),
                                cx,
                            )
                        })),
                )
                .child(
                    button(("organize-stash-pop", id), "organize_stash_pop")
                        .disabled(blocked)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.run(
                                Action::Saved(SavedAction::PopStash(id)),
                                pop_label.clone(),
                                cx,
                            )
                        })),
                )
                .child(
                    button(("organize-stash-drop", id), "organize_stash_drop")
                        .disabled(blocked)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.confirm(
                                "organize_stash_drop",
                                Action::Saved(SavedAction::DropStash(id)),
                                drop_label.clone(),
                                w,
                                cx,
                            )
                        })),
                );
            let view = cx.entity().downgrade();
            let snapshot = model.clone();
            saved = saved.child(attach(entry, move |mut menu, _, _| {
                for (key, operation, confirm) in [
                    (
                        "organize_stash_apply",
                        SavedAction::ApplyStash as fn(usize) -> SavedAction,
                        false,
                    ),
                    ("organize_stash_pop", SavedAction::PopStash, false),
                    ("organize_stash_drop", SavedAction::DropStash, true),
                ] {
                    let label = label.clone();
                    menu = menu.item(Self::menu_action(
                        key,
                        !blocked,
                        confirm,
                        view.clone(),
                        snapshot.clone(),
                        move || (Action::Saved(operation(id)), label.clone()),
                    ));
                }
                menu
            }));
        }
        for (i, shelf) in model.saved.shelves.iter().enumerate() {
            let id = shelf.id.clone();
            let detail = path_lines(&shelf.paths);
            let restore = id.clone();
            let menu_detail = detail.clone();
            let container = row()
                .child(Label::new(shelf.name.clone()).id(("organize-shelf-label", i)))
                .child(
                    button(("organize-shelf-restore", i), "organize_shelf_restore")
                        .disabled(blocked)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.run(
                                Action::Saved(SavedAction::RestoreShelf(restore.clone())),
                                detail.clone(),
                                cx,
                            )
                        })),
                );
            let view = cx.entity().downgrade();
            let snapshot = model.clone();
            saved = saved
                .child(attach(container, move |menu, _, _| {
                    let id = id.clone();
                    let detail = menu_detail.clone();
                    menu.item(Self::menu_action(
                        "organize_shelf_restore",
                        !blocked,
                        false,
                        view.clone(),
                        snapshot.clone(),
                        move || {
                            (
                                Action::Saved(SavedAction::RestoreShelf(id.clone())),
                                detail.clone(),
                            )
                        },
                    ))
                }))
                .child(div().child(path_lines(&shelf.paths)));
        }
        for (i, list) in model.saved.lists.iter().enumerate() {
            let name = list.name.clone();
            let load_name = name.clone();
            let remove_name = name.clone();
            let container = row()
                .child(Label::new(name.clone()).id(("organize-list-label", i)))
                .child(
                    button(("organize-list-select", i), "organize_list_select")
                        .disabled(blocked)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.choose_saved_list(&load_name, w, cx);
                        })),
                )
                .child(
                    button(("organize-list-remove", i), "organize_list_remove")
                        .disabled(blocked)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.run(
                                Action::Saved(SavedAction::RemoveList(remove_name.clone())),
                                remove_name.clone(),
                                cx,
                            )
                        })),
                );
            let view = cx.entity().downgrade();
            let snapshot = model.clone();
            saved = saved
                .child(attach(container, move |menu, _, _| {
                    let choose = name.clone();
                    let remove = name.clone();
                    let guard = snapshot.clone();
                    menu.item(target_item(
                        message("organize_list_select"),
                        !blocked,
                        view.clone(),
                        move |this, w, cx| {
                            this.snapshot_current(&guard) && this.choose_saved_list(&choose, w, cx)
                        },
                    ))
                    .item(Self::menu_action(
                        "organize_list_remove",
                        !blocked,
                        false,
                        view.clone(),
                        snapshot.clone(),
                        move || {
                            (
                                Action::Saved(SavedAction::RemoveList(remove.clone())),
                                remove.clone(),
                            )
                        },
                    ))
                }))
                .child(div().child(path_lines(&list.paths)));
        }

        let mut tags = section("organize-tags", "folder_tags", cx)
            .child(
                row()
                    .child(self.field(&self.tag, "organize_tag_name"))
                    .child(self.field(&self.target, "repo_start")),
            )
            .child(
                row().child(
                    button("organize-tag-create", "organize_tag_create")
                        .disabled(blocked || self.tag.read(cx).value().is_empty())
                        .on_click(cx.listener(|this, _, _, cx| {
                            let name = this.tag.read(cx).value();
                            let start = this.target.read(cx).value();
                            this.run(
                                Action::Ref(RefAction::CreateTag {
                                    name: name.as_str().into(),
                                    start: if start.is_empty() {
                                        "HEAD".into()
                                    } else {
                                        start.as_str().into()
                                    },
                                }),
                                name.to_string(),
                                cx,
                            );
                        })),
                ),
            );
        for (i, tag) in model.refs.tags().enumerate() {
            let tag = tag.to_owned();
            let detail = tag.to_string_lossy().into_owned();
            let delete = tag.clone();
            let menu_detail = detail.clone();
            let container = row()
                .child(Label::new(detail.clone()).id(("organize-tag-label", i)))
                .child(
                    button(("organize-tag-delete", i), "organize_tag_delete")
                        .disabled(blocked)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.confirm(
                                "organize_tag_delete",
                                Action::Ref(RefAction::DeleteTag(delete.clone())),
                                detail.clone(),
                                w,
                                cx,
                            )
                        })),
                );
            let view = cx.entity().downgrade();
            let snapshot = model.clone();
            tags = tags.child(attach(container, move |menu, _, _| {
                let tag = tag.clone();
                let detail = menu_detail.clone();
                menu.item(Self::menu_action(
                    "organize_tag_delete",
                    !blocked,
                    true,
                    view.clone(),
                    snapshot.clone(),
                    move || {
                        (
                            Action::Ref(RefAction::DeleteTag(tag.clone())),
                            detail.clone(),
                        )
                    },
                ))
                .item(copy_item(
                    message("menu_copy_ref"),
                    format!("refs/tags/{}", menu_detail),
                ))
            }));
        }

        let mut worktrees = section("organize-worktrees", "worktree", cx)
            .child(
                row()
                    .child(self.field(&self.destination, "repo_destination"))
                    .child(self.field(&self.branch, "organize_branch_optional")),
            )
            .child(
                row().child(
                    button("organize-worktree-create", "organize_worktree_create")
                        .disabled(blocked || self.destination.read(cx).value().is_empty())
                        .on_click(cx.listener(|this, _, _, cx| {
                            let path = PathBuf::from(this.destination.read(cx).value().as_str());
                            let name = this.branch.read(cx).value();
                            let detail = path.display().to_string();
                            this.run(
                                Action::Worktree(WorktreeAction::Create {
                                    path,
                                    branch: (!name.is_empty()).then(|| name.as_str().into()),
                                }),
                                detail,
                                cx,
                            );
                        })),
                ),
            );
        for (i, managed) in model.worktrees.entries.iter().enumerate() {
            let entry = &managed.entry;
            let path = entry.path.clone();
            let remove = path.clone();
            let locked = entry.locked;
            let state = match managed.dirty {
                Some(true) => "organize_worktree_dirty",
                Some(false) => "organize_worktree_clean",
                None => "organize_worktree_missing",
            };
            let detail = format!(
                "{} · {}{}",
                path.display(),
                message(state),
                if locked {
                    format!(" · {}", message("organize_worktree_locked"))
                } else {
                    String::new()
                }
            );
            let lock_path = path.clone();
            let can_lock = !blocked && !managed.main;
            let can_remove = can_lock
                && !locked
                && managed.dirty == Some(false)
                && entry.path != self.tree.root_path;
            let container = row()
                .child(Label::new(detail).id(("organize-worktree-label", i)))
                .child(
                    button(
                        ("organize-worktree-lock", i),
                        if locked {
                            "organize_worktree_unlock"
                        } else {
                            "organize_worktree_lock"
                        },
                    )
                    .disabled(!can_lock)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let action = if locked {
                            WorktreeAction::Unlock(lock_path.clone())
                        } else {
                            WorktreeAction::Lock(lock_path.clone())
                        };
                        this.run(
                            Action::Worktree(action),
                            lock_path.display().to_string(),
                            cx,
                        );
                    })),
                )
                .child(
                    button(("organize-worktree-remove", i), "organize_worktree_remove")
                        .disabled(!can_remove)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.confirm(
                                "organize_worktree_remove",
                                Action::Worktree(WorktreeAction::Remove(remove.clone())),
                                remove.display().to_string(),
                                w,
                                cx,
                            )
                        })),
                );
            let view = cx.entity().downgrade();
            let snapshot = model.clone();
            worktrees = worktrees.child(attach(container, move |menu, _, _| {
                let change = path.clone();
                let remove = path.clone();
                let key = if locked {
                    "organize_worktree_unlock"
                } else {
                    "organize_worktree_lock"
                };
                menu.item(Self::menu_action(
                    key,
                    can_lock,
                    false,
                    view.clone(),
                    snapshot.clone(),
                    move || {
                        let action = if locked {
                            WorktreeAction::Unlock(change.clone())
                        } else {
                            WorktreeAction::Lock(change.clone())
                        };
                        (Action::Worktree(action), change.display().to_string())
                    },
                ))
                .item(Self::menu_action(
                    "organize_worktree_remove",
                    can_remove,
                    true,
                    view.clone(),
                    snapshot.clone(),
                    move || {
                        (
                            Action::Worktree(WorktreeAction::Remove(remove.clone())),
                            remove.display().to_string(),
                        )
                    },
                ))
                .item(copy_item(
                    message("menu_copy_path"),
                    path.display().to_string(),
                ))
            }));
        }
        page.child(
            body.child(
                content
                    .child(files.child(changed_paths.overflow_y_scrollbar()))
                    .child(saved)
                    .child(tags)
                    .child(worktrees),
            )
            .overflow_y_scrollbar(),
        )
        .child(footer)
    }
}
