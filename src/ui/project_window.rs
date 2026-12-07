use super::{Failure, Workspace, heading, message};
use crate::storage::{AppSettings, ProjectWindow, RecentFolder, RecentFolders};
use gpui_kit::{
    component::{
        ActiveTheme, TitleBar, WindowExt,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        label::Label,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RepositoryDestination {
    Add,
    Replace,
}

pub(super) const PROJECT_WINDOW_OPTIONS: [(&str, ProjectWindow); 3] = [
    ("project_window_ask", ProjectWindow::Ask),
    ("project_window_current", ProjectWindow::Current),
    ("project_window_new", ProjectWindow::New),
];

impl Workspace {
    pub(super) fn open_recent(
        &mut self,
        target: &RecentFolder,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let switching = self
            .active_folder()
            .is_some_and(|folder| folder.read(cx).location() != *target);
        if !switching {
            self.open_recent_here(target, w, cx);
            return;
        }
        match self.settings.read(cx).project_window {
            ProjectWindow::Ask => self.ask_project_window(target.clone(), w, cx),
            ProjectWindow::Current => self.open_recent_here(target, w, cx),
            ProjectWindow::New => self.open_project_window(target.clone(), cx),
        }
    }

    fn open_project_window(&mut self, target: RecentFolder, cx: &mut Context<Self>) {
        if let Err(error) = open_workspace_window(
            cx,
            self.settings.clone(),
            self.recent_folders.clone(),
            None,
            Some(target),
        ) {
            self.failure = Some(Failure::ProjectWindow(error));
            cx.notify();
        }
    }

    fn ask_project_window(&self, target: RecentFolder, w: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.weak_entity();
        let remember = Rc::new(Cell::new(false));
        let path = dunce::simplified(target.path());
        let name: SharedString = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned()
            .into();
        let path: SharedString = path.display().to_string().into();
        let current_focus = cx.focus_handle().tab_stop(true);
        let new_focus = cx.focus_handle().tab_stop(true);
        let cancel_focus = cx.focus_handle().tab_stop(true);
        w.open_dialog(cx, move |dialog, w, cx| {
            let checked = remember.clone();
            let activate = {
                let workspace = workspace.clone();
                let target = target.clone();
                let remember = remember.clone();
                move |destination, w: &mut Window, cx: &mut App| {
                    let workspace = workspace.clone();
                    let target = target.clone();
                    let remember = remember.get();
                    w.defer(cx, move |w, cx| {
                        let _ = workspace.update(cx, |this, cx| {
                            if remember {
                                let mut settings = this.settings.read(cx).clone();
                                settings.project_window = destination;
                                this.change_settings(settings, cx);
                                if this.settings.read(cx).project_window != destination {
                                    return;
                                }
                            }
                            if destination == ProjectWindow::New {
                                this.open_project_window(target, cx);
                            } else {
                                this.open_recent_here(&target, w, cx);
                            }
                        });
                    });
                }
            };
            let choice = |key, destination, focus| {
                let activate = activate.clone();
                Button::new(key)
                    .label(message(key))
                    .track_focus(focus)
                    .when(destination == ProjectWindow::Current, |button| {
                        button.primary()
                    })
                    .on_click(move |_, w, cx| {
                        w.close_dialog(cx);
                        activate(destination, w, cx);
                    })
            };
            let confirm = activate.clone();
            dialog
                .title(heading("project-window-title", "project_window_title"))
                .width((w.viewport_size().width - px(32.)).min(px(460.)))
                .on_ok({
                    let current_focus = current_focus.clone();
                    let new_focus = new_focus.clone();
                    let cancel_focus = cancel_focus.clone();
                    move |_, w, cx| {
                        if current_focus.is_focused(w) {
                            confirm(ProjectWindow::Current, w, cx);
                        } else if new_focus.is_focused(w) {
                            confirm(ProjectWindow::New, w, cx);
                        } else {
                            return cancel_focus.is_focused(w);
                        }
                        true
                    }
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .id("target-project")
                                .flex()
                                .flex_col()
                                .child(
                                    Label::new(name.clone())
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate(),
                                )
                                .child(
                                    Label::new(path.clone())
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate(),
                                )
                                .tooltip({
                                    let path = path.clone();
                                    move |w, cx| Tooltip::new(path.clone()).build(w, cx)
                                }),
                        )
                        .child(
                            Checkbox::new("remember-project-window")
                                .label(message("project_window_remember"))
                                .checked(remember.get())
                                .on_click(move |value, w, _| {
                                    checked.set(*value);
                                    w.refresh();
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    Button::new("cancel-project-window")
                                        .label(message("diff_cancel"))
                                        .track_focus(&cancel_focus)
                                        .on_click(|_, w, cx| w.close_dialog(cx)),
                                )
                                .child(choice("project_window_new", ProjectWindow::New, &new_focus))
                                .child(choice(
                                    "project_window_current",
                                    ProjectWindow::Current,
                                    &current_focus,
                                )),
                        ),
                )
        });
    }
}

pub(super) fn open_workspace_window(
    cx: &mut App,
    settings: Entity<AppSettings>,
    recent: Entity<RecentFolders>,
    failure: Option<Failure>,
    target: Option<RecentFolder>,
) -> Result<(), String> {
    let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(480.), px(360.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Patchfolio".into()),
            ..TitleBar::title_bar_options()
        }),
        app_id: Some("patchfolio".into()),
        // Install the accessibility adapter before the window becomes key.
        #[cfg(target_os = "macos")]
        show: false,
        ..TitleBar::window_options()
    };
    let (handle, _) = open_window(options, cx, |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(settings, recent, failure, target, window, cx));
        let view = workspace.downgrade();
        window.on_window_should_close(cx, move |w, cx| {
            view.update(cx, |this, cx| {
                if this.guard_folder_navigation(w, cx, |this, w, cx| {
                    this.save_session(cx);
                    w.remove_window();
                }) {
                    return false;
                }
                this.save_session(cx);
                true
            })
            .unwrap_or(true)
        });
        workspace
    })
    .map_err(|error| format!("{error:#}"))?;
    handle
        .update(cx, |_, window, _| window.activate_window())
        .map_err(|error| format!("{error:#}"))?;
    Ok(())
}
