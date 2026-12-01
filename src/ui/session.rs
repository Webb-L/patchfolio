use super::{Failure, Workspace, message, notice_summary};
use crate::storage::{AppSettings, SessionSettings};
use gpui_kit::component::{Sizable, status_bar::StatusBar};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::{path::Path, time::Duration};

impl Workspace {
    pub(super) fn restore_last_session(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_open {
            return;
        }
        let Some(active) = &self.settings.session.active_project else {
            return;
        };
        let Some(project) = self
            .settings
            .session
            .projects
            .iter()
            .find(|p| &p.path == active)
            .cloned()
        else {
            return;
        };
        self.restore_project(project, w, cx);
    }

    pub(super) fn session_snapshot(&self, cx: &App) -> SessionSettings {
        let mut session = self.settings.session.clone();
        if let Some(folder) = &self.folder {
            let (project, layout) = folder.read(cx).session_snapshot();
            let key = project.path.clone();
            if let Some(saved) = session.projects.iter_mut().find(|p| p.path == key) {
                *saved = project;
            } else {
                session.projects.insert(0, project);
            }
            session.active_project = self.workspace_open.then_some(key);
            session.layout = layout;
        }
        session
    }

    pub(super) fn queue_session_save(&mut self, cx: &mut Context<Self>) {
        if self.session_save.is_some() || self.session_snapshot(cx) == self.settings.session {
            return;
        }
        self.session_save = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = view.update(cx, |this, cx| {
                this.session_save = None;
                this.save_session(cx);
            });
        }));
    }

    pub(super) fn save_session(&mut self, cx: &mut Context<Self>) {
        let session = self.session_snapshot(cx);
        if session == self.settings.session {
            return;
        }
        let next = AppSettings {
            session,
            ..self.settings.clone()
        };
        match AppSettings::path().and_then(|path| next.save(&path)) {
            Ok(()) => {
                self.settings = next;
                if matches!(
                    self.failure,
                    Some(Failure::Settings("session_save_failed", _))
                ) {
                    self.failure = None;
                }
            }
            Err(error) => self.failure = Some(Failure::Settings("session_save_failed", error)),
        }
        cx.notify();
    }

    pub(super) fn missing_project(&self, cx: &Context<Self>) -> Option<StatusBar> {
        let path = self.missing_project.clone()?;
        let retry = path.clone();
        let status = rust_i18n::t!("session_missing_worktree", path = path.display()).into_owned();
        Some(
            notice_summary(status.into())
                .right(
                    component::button::Button::new("session-retry-project")
                        .small()
                        .label(message("session_reopen"))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            if let Some(project) = this
                                .settings
                                .session
                                .projects
                                .iter()
                                .find(|p| Path::new(&p.path) == retry)
                                .cloned()
                            {
                                this.restore_project(project, w, cx);
                            }
                        })),
                )
                .right(
                    component::button::Button::new("session-forget-project")
                        .small()
                        .label(message("session_remove"))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.missing_project = None;
                            this.forget_recent(&path, w, cx);
                        })),
                ),
        )
    }
}
