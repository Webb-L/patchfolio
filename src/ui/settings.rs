use super::{Workspace, context_menu, icons, message, project_window, theme};
use crate::storage::{AppSettings, Appearance, Language, ThemePalette};
use gpui_kit::{
    base::{Link, Radio, RadioGroup},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        label::Label,
        menu::PopupMenuItem,
        scroll::ScrollableElement,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use rust_i18n::t;

struct Preference<T, const N: usize> {
    options: [(&'static str, T); N],
    selected: fn(&AppSettings) -> T,
    apply: fn(&mut AppSettings, T),
}

impl Workspace {
    pub(super) fn settings_view(&self, width: Pixels, cx: &Context<Self>) -> impl IntoElement {
        let wide = width >= px(720.);
        let columns = if width >= px(640.) { 4 } else { 2 };
        let language = self.preference_choices(
            "language",
            Preference {
                options: [
                    ("system", Language::System),
                    ("chinese", Language::Chinese),
                    ("english", Language::English),
                ],
                selected: |settings| settings.language_preference,
                apply: |settings, value| settings.language_preference = value,
            },
            None,
            |radio, label, _, selected| preference_segment(radio, label, selected, cx),
            cx,
        );
        let project_window = self.preference_choices(
            "project_window_setting",
            Preference {
                options: project_window::PROJECT_WINDOW_OPTIONS,
                selected: |settings| settings.project_window,
                apply: |settings, value| settings.project_window = value,
            },
            None,
            |radio, label, _, selected| preference_segment(radio, label, selected, cx),
            cx,
        );
        let preview_wrap = self
            .preference_choices(
                "preview_wrap",
                Preference {
                    options: [("preview_wrap_on", true), ("preview_wrap_off", false)],
                    selected: |settings| settings.preview_wrap,
                    apply: |settings, value| settings.preview_wrap = value,
                },
                None,
                |radio, label, _, selected| preference_segment(radio, label, selected, cx),
                cx,
            )
            .tooltip(|w, cx| Tooltip::new(message("preview_wrap_details")).build(w, cx));
        let appearance = self.preference_choices(
            "settings_color_mode",
            Preference {
                options: [
                    ("system", Appearance::System),
                    ("light", Appearance::Light),
                    ("dark", Appearance::Dark),
                ],
                selected: |settings| settings.appearance,
                apply: |settings, value| settings.appearance = value,
            },
            None,
            |radio, label, _, selected| preference_segment(radio, label, selected, cx),
            cx,
        );
        let palettes = self.preference_choices(
            "theme_palette",
            Preference {
                options: theme::OPTIONS,
                selected: |settings| settings.theme_palette,
                apply: |settings, value| settings.theme_palette = value,
            },
            Some(columns),
            |radio, label, palette, selected| palette_option(radio, label, palette, selected, cx),
            cx,
        );

        div()
            .id("settings-page")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .px(if wide { px(32.) } else { px(16.) })
            .overflow_y_scrollbar()
            .child(
                div()
                    .mx_auto()
                    .w_full()
                    .max_w(px(880.))
                    .py_4()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        div()
                            .id("settings-title")
                            .role(Role::Heading)
                            .aria_level(1)
                            .aria_label(message("settings"))
                            .text_size(px(26.))
                            .line_height(px(34.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(message("settings")),
                    )
                    .child(
                        settings_section("settings_general", cx)
                            .child(preference_row("language", wide, language))
                            .child(preference_row(
                                "project_window_setting",
                                wide,
                                project_window,
                            ))
                            .child(preference_row("preview_wrap", wide, preview_wrap)),
                    )
                    .child(
                        settings_section("appearance", cx)
                            .child(preference_row("settings_color_mode", wide, appearance))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(Label::new(message("theme_palette")))
                                    .child(palettes),
                            ),
                    )
                    .child(self.credentials_settings(wide, cx))
                    .child(about_settings(wide, cx)),
            )
    }

    fn preference_choices<T: Copy + PartialEq + 'static, const N: usize>(
        &self,
        key: &'static str,
        preference: Preference<T, N>,
        tile_columns: Option<u16>,
        decorate: impl Fn(Radio, SharedString, T, bool) -> Radio,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let Preference {
            options,
            selected,
            apply,
        } = preference;
        let current = selected(self.settings.read(cx));
        let owner = cx.weak_entity();
        let update = {
            let owner = owner.clone();
            move |value, cx: &mut App| {
                let _ = owner.update(cx, |this, cx| {
                    let settings = this.settings.read(cx);
                    if selected(settings) != value {
                        let mut next = settings.clone();
                        apply(&mut next, value);
                        this.change_settings(next, cx);
                    }
                });
            }
        };
        let controls = RadioGroup::new("choices")
            .axis(Axis::Horizontal)
            .aria_label(message(key))
            .w_full()
            .grid()
            .grid_cols(tile_columns.unwrap_or(N as u16))
            .when_else(
                tile_columns.is_some(),
                |group| group.gap_2(),
                |group| preference_frame(group.gap_1().p_0p5(), cx),
            )
            .children(
                options
                    .into_iter()
                    .enumerate()
                    .map(|(index, (key, value))| {
                        let active = current == value;
                        let update = update.clone();
                        let label = message(key);
                        let radio = Radio::new(key)
                            .checked(active)
                            .accessibility_label(label.clone())
                            .set_position(index + 1, N)
                            .on_change(move |_, _, _, cx| update(value, cx));
                        decorate(radio, label, value, active)
                    }),
            );
        context_menu::attach(div().id(key).child(controls), move |mut menu, _, cx| {
            let Some(workspace) = owner.upgrade() else {
                return menu;
            };
            let current = selected(workspace.read(cx).settings.read(cx));
            for (key, value) in options {
                let update = update.clone();
                menu = menu.item(
                    PopupMenuItem::new(message(key))
                        .checked(current == value)
                        .on_click(move |_, _, cx| update(value, cx)),
                );
            }
            menu
        })
    }

    fn credentials_settings(&self, wide: bool, cx: &Context<Self>) -> impl IntoElement {
        let count = crate::git::credentials::session_account_count();
        let https: SharedString = if count == 0 {
            message("credentials_settings_summary_none")
        } else {
            t!("credentials_settings_summary_accounts", count = count)
                .into_owned()
                .into()
        };
        let ssh: SharedString = match crate::git::credentials::active_ssh_identity() {
            Some(path) => t!(
                "credentials_ssh_selected",
                path = dunce::simplified(&path).display()
            )
            .into_owned()
            .into(),
            None => message("credentials_ssh_system_default"),
        };
        let status = |value| preference_value(Label::new(value).min_w_0().whitespace_normal(), cx);
        settings_section("credentials_dialog_title", cx)
            .child(preference_row("credentials_tab_https", wide, status(https)))
            .child(preference_row("credentials_tab_ssh", wide, status(ssh)))
            .child(
                div()
                    .flex()
                    .when(wide, |d| d.justify_end())
                    .child(settings_control(
                        wide,
                        preference_frame(div().p_0p5(), cx).child(
                            Button::new("settings-manage-credentials")
                                .ghost()
                                .w_full()
                                .min_h_8()
                                .icon(assets::IconName::KeyRound)
                                .label(message("credentials_settings_manage"))
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.open_credentials(w, cx)),
                                ),
                        ),
                    )),
            )
    }
}

fn about_settings(wide: bool, cx: &App) -> impl IntoElement {
    let repository = env!("CARGO_PKG_REPOSITORY");
    let releases = crate::release_notifications::releases_page();
    settings_section("about_patchfolio", cx).child(settings_row(
        "about-details",
        wide,
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(img(icons::APP_ICON_PATH).size_8().flex_none())
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Patchfolio")),
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(preference_value(
                div()
                    .flex()
                    .min_w_0()
                    .flex_wrap()
                    .gap_x_4()
                    .gap_y_1()
                    .child(Label::new(t!(
                        "about_version",
                        version = env!("CARGO_PKG_VERSION")
                    )))
                    .child(Label::new(t!(
                        "about_license",
                        license = env!("CARGO_PKG_LICENSE")
                    ))),
                cx,
            ))
            .child(
                preference_frame(
                    div()
                        .grid()
                        .grid_cols(if releases.is_some() { 2 } else { 1 })
                        .gap_1()
                        .p_0p5(),
                    cx,
                )
                .child(about_link(
                    "about-repository",
                    "about_repository",
                    repository,
                    cx,
                ))
                .when_some(releases, |row, url| {
                    row.child(about_link(
                        "about-releases",
                        "about_releases",
                        url.as_str(),
                        cx,
                    ))
                }),
            ),
    ))
}

fn about_link(id: &'static str, title: &'static str, url: &str, cx: &App) -> Link {
    let ring = cx.theme().ring;
    let hover = cx.theme().accent;
    let url = SharedString::from(url.to_owned());
    let title = message(title);
    Link::new(id)
        .href(url.clone())
        .open_with(|url, _, _, cx| cx.open_url(url))
        .accessibility_label(title.clone())
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .rounded(px(4.))
        .px_1()
        .min_h_8()
        .flex()
        .items_center()
        .justify_center()
        .min_w_0()
        .border_1()
        .border_color(transparent_black())
        .focus_visible(move |style| preference_focus(style, ring))
        .tooltip(move |w, cx| Tooltip::new(url.clone()).build(w, cx))
        .child(div().min_w_0().text_center().child(title))
}

fn settings_section(key: &'static str, cx: &App) -> Stateful<Div> {
    let title = message(key);
    div()
        .id(key)
        .role(Role::Group)
        .aria_label(title.clone())
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .id("section-title")
                .role(Role::Heading)
                .aria_level(2)
                .aria_label(title.clone())
                .pb_1p5()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
}

fn preference_row(key: &'static str, wide: bool, controls: impl IntoElement) -> impl IntoElement {
    settings_row(key, wide, Label::new(message(key)), controls)
}

fn settings_row(
    key: &'static str,
    wide: bool,
    label: impl IntoElement,
    controls: impl IntoElement,
) -> Stateful<Div> {
    div()
        .id(key)
        .flex()
        .gap_2()
        .when_else(
            wide,
            |row| row.items_center().justify_between(),
            |row| row.flex_col(),
        )
        .child(label)
        .child(settings_control(wide, controls))
}

fn settings_control(wide: bool, controls: impl IntoElement) -> Div {
    div()
        .w_full()
        .when(wide, |control| control.w(px(408.)).flex_none())
        .child(controls)
}

fn preference_frame<S: Styled>(element: S, cx: &App) -> S {
    element
        .rounded(px(6.))
        .border_1()
        .border_color(cx.theme().input)
        .bg(cx.theme().muted)
}

fn preference_value(value: impl IntoElement, cx: &App) -> Div {
    preference_frame(div(), cx)
        .flex()
        .items_center()
        .min_h(px(38.))
        .px_3()
        .py_1()
        .child(value)
}

fn preference_segment(radio: Radio, label: SharedString, selected: bool, cx: &App) -> Radio {
    let ring = cx.theme().ring;
    let hover = cx.theme().accent;
    radio
        .flex()
        .items_center()
        .justify_center()
        .gap_1p5()
        .min_w_0()
        .min_h_8()
        .px_1()
        .rounded(px(4.))
        .border_1()
        .border_color(transparent_black())
        .focus_visible(move |style| preference_focus(style, ring))
        .when_else(
            selected,
            |radio| {
                radio
                    .bg(cx.theme().sidebar_accent)
                    .text_color(cx.theme().sidebar_accent_foreground)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(Icon::new(IconName::Check).xsmall().flex_none())
            },
            |radio| radio.hover(move |style| style.bg(hover)),
        )
        .child(div().min_w_0().text_center().child(label))
}

fn palette_option(
    radio: Radio,
    label: SharedString,
    palette: ThemePalette,
    selected: bool,
    cx: &App,
) -> Radio {
    let ring = cx.theme().ring;
    let hover = cx.theme().accent;
    let preview = theme::palette_preview(palette, cx.theme().mode.is_dark());
    let detail = preview.foreground.opacity(0.32);
    radio
        .min_w_0()
        .p_1()
        .flex()
        .flex_col()
        .gap_1()
        .rounded(px(6.))
        .border_1()
        .border_color(if selected {
            cx.theme().primary
        } else {
            cx.theme().border
        })
        .when_else(
            selected,
            |radio| {
                radio
                    .bg(cx.theme().sidebar_accent)
                    .text_color(cx.theme().sidebar_accent_foreground)
            },
            |radio| radio.hover(move |style| style.bg(hover)),
        )
        .focus_visible(move |style| preference_focus(style, ring))
        .child(
            div()
                .flex()
                .h(px(30.))
                .rounded(px(3.))
                .overflow_hidden()
                .border_1()
                .border_color(preview.foreground.opacity(0.18))
                .bg(preview.canvas)
                .child(
                    div()
                        .w(relative(0.27))
                        .bg(preview.sidebar)
                        .px_1()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap_1()
                        .child(preview_line(1., px(3.), preview.accent))
                        .child(preview_line(0.63, px(2.), detail)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap_1()
                        .child(preview_line(0.56, px(2.), detail).ml_2())
                        .child(
                            div()
                                .bg(preview.selection)
                                .h_2()
                                .flex()
                                .items_center()
                                .px_2()
                                .child(preview_line(0.76, px(2.), preview.accent)),
                        )
                        .child(preview_line(0.41, px(2.), detail).ml_2()),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .px_1()
                .text_xs()
                .child(div().min_w_0().truncate().child(label))
                .when(selected, |row| {
                    row.child(Icon::new(IconName::Check).xsmall().flex_none())
                }),
        )
}

fn preview_line(width: f32, height: Pixels, color: Hsla) -> Div {
    div().w(relative(width)).h(height).rounded_sm().bg(color)
}

fn preference_focus(style: StyleRefinement, ring: Hsla) -> StyleRefinement {
    style.border_color(ring).shadow(vec![
        BoxShadow::new(px(0.), px(0.), ring.opacity(0.5)).spread_radius(px(1.)),
    ])
}
