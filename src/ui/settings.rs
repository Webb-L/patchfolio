use super::{Workspace, context_menu, icons, message, project_window, theme};
use crate::storage::{AppSettings, Appearance, Language, ThemePalette};
use gpui_kit::{
    base::{Link, Radio, RadioGroup},
    component::{
        ActiveTheme, Icon, IconName, Sizable, button::Button, label::Label, menu::PopupMenuItem,
        scroll::ScrollableElement,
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
                            )),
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
                    .child(self.credentials_settings(cx))
                    .child(about_settings(cx)),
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
                |group| {
                    group
                        .gap_1()
                        .rounded(px(6.))
                        .p_0p5()
                        .border_1()
                        .border_color(cx.theme().input)
                        .bg(cx.theme().muted)
                },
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

    fn credentials_settings(&self, cx: &Context<Self>) -> impl IntoElement {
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
        settings_section("credentials_dialog_title", cx).child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .gap_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(Label::new(https).whitespace_normal())
                        .child(Label::new(ssh).whitespace_normal()),
                )
                .child(
                    Button::new("settings-manage-credentials")
                        .outline()
                        .icon(assets::IconName::KeyRound)
                        .label(message("credentials_settings_manage"))
                        .on_click(cx.listener(|this, _, w, cx| this.open_credentials(w, cx))),
                ),
        )
    }
}

fn about_settings(cx: &App) -> impl IntoElement {
    let repository = env!("CARGO_PKG_REPOSITORY");
    let repository_label = message("about_repository");
    let ring = cx.theme().ring;
    settings_section("about_patchfolio", cx).child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_start()
                    .min_w_0()
                    .gap_3()
                    .child(img(icons::APP_ICON_PATH).size_8().flex_none())
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_x_4()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(Label::new(t!(
                                        "about_version",
                                        version = env!("CARGO_PKG_VERSION")
                                    )))
                                    .child(Label::new(t!(
                                        "about_license",
                                        license = env!("CARGO_PKG_LICENSE")
                                    ))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .child(Label::new(repository_label.clone()))
                                    .child(
                                        Link::new("about-repository")
                                            .href(repository)
                                            .open_with(|url, _, _, cx| cx.open_url(url))
                                            .accessibility_label(format!(
                                                "{repository_label} {repository}"
                                            ))
                                            .cursor_pointer()
                                            .underline()
                                            .text_color(cx.theme().link)
                                            .rounded(px(4.))
                                            .px_1()
                                            .min_h_8()
                                            .flex()
                                            .items_center()
                                            .border_1()
                                            .border_color(transparent_black())
                                            .focus_visible(move |style| {
                                                preference_focus(style, ring)
                                            })
                                            .child(repository),
                                    ),
                            ),
                    ),
            )
            .when_some(crate::release_notifications::releases_page(), |row, url| {
                row.child(
                    Button::new("about-releases")
                        .outline()
                        .label(message("about_releases"))
                        .on_click(move |_, _, cx| cx.open_url(url.as_str())),
                )
            }),
    )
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
    div()
        .id(key)
        .flex()
        .gap_2()
        .when_else(
            wide,
            |row| row.items_center().justify_between(),
            |row| row.flex_col(),
        )
        .child(Label::new(message(key)))
        .child(
            div()
                .w_full()
                .when(wide, |control| control.w(px(408.)).flex_none())
                .child(controls),
        )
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
