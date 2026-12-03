use super::{Workspace, message};
use crate::{
    release_notifications::{Release, ReleaseVersion, check_for_update},
    storage::{dismiss_release, dismissed_release},
};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable,
        button::{Button, ButtonVariants},
        label::Label,
        status_bar::StatusBar,
    },
    prelude::*,
    *,
};
use rust_i18n::t;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dismissal {
    Ready,
    Saving,
    Failed,
}

pub(super) struct ReleaseNotice {
    release: Release,
    dismissal: Dismissal,
}

impl Workspace {
    pub(super) fn start_release_check(window: &mut Window, cx: &mut Context<Self>) {
        let check = cx.background_executor().spawn(async {
            let release = check_for_update()?;
            let dismissed = dismissed_release().ok()?;
            if dismissed.is_some_and(|version| release.version <= version) {
                return None;
            }
            Some(release)
        });
        cx.spawn_in(window, async move |view, cx| {
            let Some(release) = check.await else { return };
            let _ = view.update_in(cx, |this, _, cx| {
                this.release_notice = Some(ReleaseNotice {
                    release,
                    dismissal: Dismissal::Ready,
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn release_notice(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let notice = self.release_notice.as_ref()?;
        let view_version = notice.release.version.clone();
        let dismiss_version = view_version.clone();
        let available = t!("release_available", version = view_version.as_str()).into_owned();
        let (role, text) = if notice.dismissal == Dismissal::Failed {
            (
                Role::Alert,
                format!("{available} · {}", message("release_dismiss_failed")),
            )
        } else {
            (Role::Status, available)
        };
        let text: SharedString = text.into();
        Some(
            div()
                .id("release-notice")
                .track_focus(&self.release_notice_focus)
                .tab_stop(false)
                .child(
                    StatusBar::new()
                        .px_3()
                        .text_size(px(13.))
                        .text_color(cx.theme().foreground)
                        .child(
                            div()
                                .id("release-notice-text")
                                .role(role)
                                .aria_label(text.clone())
                                .min_w_0()
                                .child(Label::new(text).truncate()),
                        )
                        .right(
                            Button::new("release-view")
                                .ghost()
                                .label(message("release_view"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(notice) = &this.release_notice
                                        && notice.release.version == view_version
                                    {
                                        cx.open_url(notice.release.url.as_str());
                                    }
                                })),
                        )
                        .right(
                            Button::new("release-dismiss")
                                .ghost()
                                .label(message("notice_dismiss"))
                                .disabled(notice.dismissal == Dismissal::Saving)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.dismiss_release_notice(
                                        dismiss_version.clone(),
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                ),
        )
    }

    fn dismiss_release_notice(
        &mut self,
        version: ReleaseVersion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(notice) = &mut self.release_notice else {
            return;
        };
        if notice.release.version != version || notice.dismissal == Dismissal::Saving {
            return;
        }
        notice.dismissal = Dismissal::Saving;
        cx.notify();
        let save = cx.background_executor().spawn(async move {
            let result = dismiss_release(&version);
            (version, result)
        });
        cx.spawn_in(window, async move |view, cx| {
            let (version, result) = save.await;
            let _ = view.update_in(cx, |this, window, cx| {
                let Some(notice) = &mut this.release_notice else {
                    return;
                };
                if notice.release.version != version {
                    return;
                }
                if result.is_ok() {
                    if this.release_notice_focus.contains_focused(window, cx) {
                        window.focus_next(cx);
                        if this.release_notice_focus.contains_focused(window, cx) {
                            window.focus_next(cx);
                        }
                    }
                    this.release_notice = None;
                } else {
                    notice.dismissal = Dismissal::Failed;
                }
                cx.notify();
            });
        })
        .detach();
    }
}
