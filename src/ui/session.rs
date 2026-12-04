use super::{Failure, Workspace, message, notice_summary};
use crate::storage::{AppSettings, SessionLayout, SessionProject};
use gpui_kit::component::{Sizable, status_bar::StatusBar};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::{path::Path, time::Duration};

impl Workspace {
    pub(super) fn restore_last_session(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.workspace_open {
            return;
        }
        let session = &self.settings.read(cx).session;
        let Some(active) = &session.active_project else {
            return;
        };
        let Some(project) = session.projects.iter().find(|p| &p.path == active).cloned() else {
            return;
        };
        self.restore_project(project, w, cx);
    }

    fn session_snapshot(&self, cx: &App) -> Option<(SessionProject, SessionLayout, bool)> {
        self.folder.as_ref().map(|folder| {
            let (project, layout) = folder.read(cx).session_snapshot();
            (project, layout, self.workspace_open)
        })
    }

    pub(super) fn queue_session_save(&mut self, cx: &mut Context<Self>) {
        if self.session_save.is_some() || self.session_snapshot(cx) == self.saved_session {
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
        let Some(snapshot) = self.session_snapshot(cx) else {
            return;
        };
        if self.saved_session.as_ref() == Some(&snapshot) {
            return;
        }
        let (project, layout, open) = &snapshot;
        let settings = self.settings.read(cx);
        let mut next = settings.clone();
        let session = &mut next.session;
        if let Some(saved) = session.projects.iter_mut().find(|p| p.path == project.path) {
            *saved = project.clone();
        } else {
            session.projects.insert(0, project.clone());
        }
        let opening = *open
            && self
                .saved_session
                .as_ref()
                .is_none_or(|(previous, _, was_open)| !was_open || previous.path != project.path);
        if opening {
            session.active_project = Some(project.path.clone());
        } else if !open && session.active_project.as_ref() == Some(&project.path) {
            session.active_project = None;
        }
        if opening
            || self
                .saved_session
                .as_ref()
                .is_none_or(|(_, saved, _)| saved != layout)
        {
            session.layout = *layout;
        }
        let result = if next == *settings {
            Ok(())
        } else {
            AppSettings::path().and_then(|path| next.save(&path))
        };
        match result {
            Ok(()) => {
                self.settings
                    .update(cx, |settings, _| settings.session = next.session);
                self.saved_session = Some(snapshot);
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
                                .read(cx)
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
