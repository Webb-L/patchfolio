use gpui_kit::{
    App, Global, Hsla, Window,
    component::{Theme, ThemeMode, highlighter::SyntaxColors},
    rgb,
};

use crate::{
    git::diff::FileStatus,
    storage::{Appearance, ThemePalette},
};

pub(super) const OPTIONS: [(&str, ThemePalette); 8] = [
    ("theme_classic", ThemePalette::Classic),
    ("theme_celadon", ThemePalette::Celadon),
    ("theme_dusk", ThemePalette::Dusk),
    ("theme_sand", ThemePalette::Sand),
    ("theme_mist_blue", ThemePalette::MistBlue),
    ("theme_moss", ThemePalette::Moss),
    ("theme_rose", ThemePalette::Rose),
    ("theme_ink", ThemePalette::Ink),
];

struct ActivePalette(ThemePalette);
impl Global for ActivePalette {}

pub(super) fn active_palette(cx: &App) -> ThemePalette {
    cx.try_global::<ActivePalette>()
        .map_or(ThemePalette::default(), |palette| palette.0)
}

pub(super) struct PalettePreview {
    pub canvas: Hsla,
    pub sidebar: Hsla,
    pub foreground: Hsla,
    pub accent: Hsla,
    pub selection: Hsla,
}

pub(super) fn palette_preview(palette: ThemePalette, dark: bool) -> PalettePreview {
    let palette = Palette::for_theme(palette);
    let index = usize::from(dark);
    PalettePreview {
        canvas: rgb(palette.background[index]).into(),
        sidebar: rgb(palette.sidebar[index]).into(),
        foreground: rgb(palette.foreground[index]).into(),
        accent: rgb(palette.primary[index]).into(),
        selection: rgb(palette.selected[index]).into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatusTone {
    Success,
    Danger,
    Warning,
}

fn status_rgb(tone: StatusTone, dark: bool) -> (u32, u32, u32) {
    match (tone, dark) {
        (StatusTone::Success, false) => (0xe2f5ea, 0x135a3a, 0xa8dec0),
        (StatusTone::Success, true) => (0x15372c, 0x8de3b3, 0x265e4b),
        (StatusTone::Danger, false) => (0xfbe8ea, 0x8e2b39, 0xefc0c7),
        (StatusTone::Danger, true) => (0x442632, 0xffb2bc, 0x6c3d4f),
        (StatusTone::Warning, false) => (0xfff0d8, 0x754400, 0xedd0a1),
        (StatusTone::Warning, true) => (0x42311d, 0xffd097, 0x6b4f2e),
    }
}

/// Semantic badge/alert colors matching DESIGN.md (`(background, foreground, border)`).
pub(super) fn status_colors(tone: StatusTone, dark: bool) -> (Hsla, Hsla, Hsla) {
    let (bg, fg, border) = status_rgb(tone, dark);
    (rgb(bg).into(), rgb(fg).into(), rgb(border).into())
}

fn mix_rgb(base: u32, tint: u32, percent: u32) -> u32 {
    [16, 8, 0].into_iter().fold(0, |result, shift| {
        let a = (base >> shift) & 0xff;
        let b = (tint >> shift) & 0xff;
        result | (((a * (100 - percent) + b * percent + 50) / 100) << shift)
    })
}

fn change_file_rgb(status: Option<FileStatus>, dark: bool, palette: &Palette) -> (u32, u32) {
    let colors = match status {
        Some(FileStatus::Added) => [(0xd4f4cc, 0x0c552b), (0x0e3925, 0x9bf2b5)],
        Some(FileStatus::Deleted) => [(0xffe4e7, 0x8c202d), (0x4d222b, 0xffaeb8)],
        Some(FileStatus::Modified) => [(0xd7edff, 0x184a91), (0x142f56, 0xafd3ff)],
        Some(FileStatus::Renamed) => [(0xeae9ff, 0x523088), (0x35224e, 0xd9befc)],
        Some(FileStatus::Copied) => [(0xbff5f7, 0x07595b), (0x08343a, 0x8de8e7)],
        Some(FileStatus::TypeChanged) => [(0xffe4f4, 0x7c246d), (0x47213e, 0xf5b7e6)],
        Some(FileStatus::Unmerged) => [(0xffedb2, 0x703c00), (0x47300f, 0xffd18c)],
        None => [(0xe8ebee, 0x384152), (0x303237, 0xd7dde8)],
    };
    let mode = usize::from(dark);
    let (bg, fg) = colors[mode];
    let primary = palette.primary[mode];
    let wash = if dark {
        mix_rgb(primary, 0, 72)
    } else {
        mix_rgb(primary, 0xffffff, 88)
    };
    (
        mix_rgb(bg, wash, 42),
        mix_rgb(fg, palette.selected_foreground[mode], 25),
    )
}

/// Changes tree row colors, with `None` representing an untracked file.
pub(super) fn change_file_colors(
    status: Option<FileStatus>,
    dark: bool,
    palette: ThemePalette,
) -> (Hsla, Hsla) {
    let (bg, fg) = change_file_rgb(status, dark, &Palette::for_theme(palette));
    (rgb(bg).into(), rgb(fg).into())
}

const IGNORED_FILE_FOREGROUND: [u32; 2] = [0x4d355a, 0xd8c5e6];
const HIDDEN_FILE_OPACITY: f32 = 0.8;
const IGNORED_FILE_OPACITY: f32 = 0.82;
const HIDDEN_IGNORED_FILE_OPACITY: f32 = 0.79;

pub(super) fn file_tree_foreground(theme: &Theme, hidden: bool, ignored: bool) -> Hsla {
    if ignored {
        let color: Hsla = rgb(IGNORED_FILE_FOREGROUND[usize::from(theme.mode.is_dark())]).into();
        color.opacity(if hidden {
            HIDDEN_IGNORED_FILE_OPACITY
        } else {
            IGNORED_FILE_OPACITY
        })
    } else if hidden {
        theme.foreground.opacity(HIDDEN_FILE_OPACITY)
    } else {
        theme.foreground
    }
}

pub(super) fn file_tree_row_colors(
    base: Hsla,
    tint: Hsla,
    current: bool,
    ignored: bool,
) -> [Hsla; 3] {
    let strength = if ignored { 0.55 } else { 1. };
    [
        base.blend(tint.opacity(if current { 0.11 * strength } else { 0. })),
        base.blend(tint.opacity(if current { 0.15 } else { 0.08 } * strength)),
        base.blend(tint.opacity(0.18 * strength)),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SyntaxToken {
    Comment,
    Keyword,
    String,
    Constant,
    Function,
    Type,
}

impl SyntaxToken {
    pub(super) fn color(self, dark: bool) -> u32 {
        let colors = match self {
            Self::Comment => [0x4a586a, 0xb4c1d1],
            Self::Keyword => [0x633699, 0xd9baff],
            Self::String => [0x17633e, 0xa3e6bd],
            Self::Constant => [0x864515, 0xffc58f],
            Self::Function => [0x225593, 0xa3ceff],
            Self::Type => [0x175965, 0x96dbe0],
        };
        colors[usize::from(dark)]
    }
}

fn editor_colors(syntax: &mut SyntaxColors, dark: bool) {
    let template = syntax.keyword;
    let style = |token: SyntaxToken| {
        template.map(|mut style| {
            style.color = Some(rgb(token.color(dark)).into());
            style
        })
    };
    syntax.comment = style(SyntaxToken::Comment);
    syntax.comment_doc = syntax.comment;
    syntax.keyword = style(SyntaxToken::Keyword);
    syntax.preproc = syntax.keyword;
    syntax.string = style(SyntaxToken::String);
    syntax.string_regex = syntax.string;
    syntax.constant = style(SyntaxToken::Constant);
    syntax.boolean = syntax.constant;
    syntax.number = syntax.constant;
    syntax.string_escape = syntax.constant;
    syntax.function = style(SyntaxToken::Function);
    syntax.attribute = syntax.function;
    syntax.type_ = style(SyntaxToken::Type);
    syntax.tag = syntax.type_;
}

pub(super) fn apply(
    appearance: Appearance,
    palette: ThemePalette,
    window: &mut Window,
    cx: &mut App,
) {
    cx.set_global(ActivePalette(palette));
    let mode = match appearance {
        Appearance::System => window.appearance().into(),
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    };
    Theme::change(mode, Some(window), cx);
    let colors = Palette::for_theme(palette);
    let index = usize::from(mode.is_dark());
    let color = |pair: [u32; 2]| -> Hsla { rgb(pair[index]).into() };
    Theme::update(cx, |theme| {
        let highlight = std::sync::Arc::make_mut(&mut theme.highlight_theme);
        editor_colors(&mut highlight.style.syntax, mode.is_dark());
        let c = &mut theme.colors;
        c.background = color(colors.background);
        c.sidebar = color(colors.sidebar);
        c.muted = color(colors.toolbar);
        c.foreground = color(colors.foreground);
        c.muted_foreground = color(colors.muted_foreground);
        c.border = color(colors.border);
        c.input = color(colors.input);

        c.button_primary = color(colors.primary);
        c.button_primary_foreground = color(colors.primary_foreground);
        c.button_primary_hover = color(colors.primary_hover);
        c.button_primary_active = color(colors.primary_active);
        c.primary = c.button_primary;
        c.primary_foreground = c.button_primary_foreground;
        c.primary_hover = c.button_primary_hover;
        c.primary_active = c.button_primary_active;

        c.accent = color(colors.hover);
        c.accent_foreground = c.foreground;
        c.button = c.background;
        c.button_foreground = c.foreground;
        c.button_hover = c.accent;
        c.button_active = color(colors.selected);
        c.button_secondary = c.muted;
        c.button_secondary_foreground = c.foreground;
        c.button_secondary_hover = c.accent;
        c.button_secondary_active = c.button_active;
        c.secondary = c.button_secondary;
        c.secondary_foreground = c.foreground;
        c.secondary_hover = c.accent;
        c.secondary_active = c.button_active;

        c.ring = color(colors.focus);
        c.caret = c.foreground;
        c.selection = c.button_active;
        c.link = c.primary;
        c.link_hover = c.ring;
        c.link_active = c.primary_active;
        c.scrollbar_thumb = c.input;
        c.scrollbar_thumb_hover = c.muted_foreground;

        c.sidebar_accent = c.button_active;
        c.sidebar_accent_foreground = color(colors.selected_foreground);
        c.sidebar_foreground = c.foreground;
        c.sidebar_border = c.border;
        c.sidebar_primary = c.primary;
        c.sidebar_primary_foreground = c.primary_foreground;
        c.popover = c.background;
        c.popover_foreground = c.foreground;
        c.title_bar = c.muted;
        c.title_bar_border = c.border;

        c.list = c.background;
        c.list_even = c.background;
        c.list_head = c.muted;
        c.list_hover = c.accent;
        c.list_active = c.sidebar_accent;
        c.list_active_border = c.ring;
        c.table = c.list;
        c.table_even = c.list_even;
        c.table_hover = c.list_hover;
        c.table_active = c.list_active;
        c.table_active_border = c.list_active_border;
        c.table_head = c.muted;
        c.table_head_foreground = c.muted_foreground;
        c.table_foot = c.muted;
        c.table_foot_foreground = c.muted_foreground;
        c.table_row_border = c.border;
        c.tab = c.muted;
        c.tab_foreground = c.muted_foreground;
        c.tab_active = c.sidebar_accent;
        c.tab_active_foreground = c.sidebar_accent_foreground;
        c.tab_bar = c.muted;
        c.tab_bar_segmented = c.sidebar;
        c.danger_foreground = color([0x8e2b39, 0xffb2bc]);
        c.button_danger_foreground = c.danger_foreground;
    });
}

struct Palette {
    background: [u32; 2],
    sidebar: [u32; 2],
    toolbar: [u32; 2],
    foreground: [u32; 2],
    muted_foreground: [u32; 2],
    border: [u32; 2],
    input: [u32; 2],
    primary: [u32; 2],
    primary_foreground: [u32; 2],
    primary_hover: [u32; 2],
    primary_active: [u32; 2],
    hover: [u32; 2],
    selected: [u32; 2],
    selected_foreground: [u32; 2],
    // GPUI Kit draws the outer focus ring at half opacity.
    focus: [u32; 2],
}

impl Palette {
    fn for_theme(theme: ThemePalette) -> Self {
        match theme {
            ThemePalette::Classic => Self {
                background: [0xffffff, 0x141a22],
                sidebar: [0xeef2f6, 0x1b2430],
                toolbar: [0xf7f9fc, 0x202a36],
                foreground: [0x172130, 0xe8eef6],
                muted_foreground: [0x46586d, 0xadbbcd],
                border: [0xcdd6e2, 0x3d4c5e],
                input: [0x77889b, 0x70839b],
                primary: [0x245ac7, 0x8fb4ff],
                primary_foreground: [0xffffff, 0x0f1e35],
                primary_hover: [0x204fab, 0xa7c5ff],
                primary_active: [0x193f91, 0xbed3ff],
                hover: [0xe7eef8, 0x263445],
                selected: [0xdae7ff, 0x263e63],
                selected_foreground: [0x193f91, 0xd8e7ff],
                focus: [0x0a1c41, 0xc2daff],
            },
            ThemePalette::Celadon => Self {
                background: [0xfbfdfd, 0x132022],
                sidebar: [0xebf3f3, 0x1a2b2d],
                toolbar: [0xf3f8f8, 0x203537],
                foreground: [0x172a2b, 0xe6f3f3],
                muted_foreground: [0x426165, 0xb0c7c7],
                border: [0xdbdfe0, 0x313e3f],
                input: [0x6a8283, 0x789292],
                primary: [0x006b70, 0x79dbd8],
                primary_foreground: [0xffffff, 0x10282a],
                primary_hover: [0x005a5d, 0x93e4e1],
                primary_active: [0x00484c, 0xb1efec],
                hover: [0xe6f7f6, 0x1b3639],
                selected: [0xd7f3f1, 0x21464a],
                selected_foreground: [0x07474a, 0xd3f7f4],
                focus: [0x002426, 0xa0eae6],
            },
            ThemePalette::Dusk => Self {
                background: [0xfcfbff, 0x1c1826],
                sidebar: [0xf0edf7, 0x282239],
                toolbar: [0xf7f4fc, 0x302842],
                foreground: [0x231d31, 0xeee8f7],
                muted_foreground: [0x5f5472, 0xc1b4d4],
                border: [0xdedce2, 0x393543],
                input: [0x7c728a, 0x8c7da0],
                primary: [0x6547ad, 0xbda7ff],
                primary_foreground: [0xffffff, 0x241739],
                primary_hover: [0x573a98, 0xcdbbff],
                primary_active: [0x49327e, 0xdeceff],
                hover: [0xf3eefe, 0x2d2342],
                selected: [0xede5fd, 0x3a2b57],
                selected_foreground: [0x49327e, 0xe8dbff],
                focus: [0x211838, 0xd4c3ff],
            },
            ThemePalette::Sand => Self {
                background: [0xfffcf7, 0x211b17],
                sidebar: [0xf5eee3, 0x2d251e],
                toolbar: [0xfbf5ec, 0x352c24],
                foreground: [0x30251d, 0xf4ebdd],
                muted_foreground: [0x66564a, 0xd2bda9],
                border: [0xe2ded8, 0x3f3833],
                input: [0x827465, 0x9a8271],
                primary: [0x7f5027, 0xe7b27f],
                primary_foreground: [0xffffff, 0x301f13],
                primary_hover: [0x6c411f, 0xf3c094],
                primary_active: [0x583719, 0xffd2aa],
                hover: [0xf7ede2, 0x392a20],
                selected: [0xf1e2d2, 0x4a3527],
                selected_foreground: [0x583719, 0xffe0bd],
                focus: [0x27170c, 0xf5cba5],
            },
            ThemePalette::MistBlue => Self {
                background: [0xf8fbfe, 0x151d2a],
                sidebar: [0xe7eff7, 0x1d2b3c],
                toolbar: [0xf0f5fa, 0x223247],
                foreground: [0x192a3b, 0xe9f2fc],
                muted_foreground: [0x415b73, 0xafbcd0],
                border: [0xd9dee3, 0x333b47],
                input: [0x6f879d, 0x7e93ae],
                primary: [0x2d5d87, 0x94c9f3],
                primary_foreground: [0xffffff, 0x142635],
                primary_hover: [0x254e73, 0xa9d8f8],
                primary_active: [0x1f4060, 0xc1e2fb],
                hover: [0xe7f1fb, 0x1c3045],
                selected: [0xdaeaf8, 0x213d58],
                selected_foreground: [0x204767, 0xd8ebfd],
                focus: [0x0e1d29, 0xaedbff],
            },
            ThemePalette::Moss => Self {
                background: [0xf9fbf5, 0x181e15],
                sidebar: [0xedf2e1, 0x222a1e],
                toolbar: [0xf3f6ea, 0x293224],
                foreground: [0x252e1f, 0xeaf2e0],
                muted_foreground: [0x506040, 0xbbc7af],
                border: [0xdbded7, 0x353c31],
                input: [0x77886b, 0x889b7a],
                primary: [0x466027, 0xbddc91],
                primary_foreground: [0xffffff, 0x202d14],
                primary_hover: [0x3c5221, 0xcbe6a4],
                primary_active: [0x32451c, 0xddf1be],
                hover: [0xecf3de, 0x293521],
                selected: [0xe2edcd, 0x35462a],
                selected_foreground: [0x34491f, 0xe3f2cd],
                focus: [0x161e0c, 0xcbe8a4],
            },
            ThemePalette::Rose => Self {
                background: [0xfffafb, 0x231820],
                sidebar: [0xf6e9ee, 0x30212b],
                toolbar: [0xfcf1f5, 0x382633],
                foreground: [0x34222b, 0xf7eaf0],
                muted_foreground: [0x694f5c, 0xd2b8c6],
                border: [0xe3dcde, 0x41353d],
                input: [0x9e788a, 0xa28396],
                primary: [0x903254, 0xf1a5c5],
                primary_foreground: [0xffffff, 0x3a1b2c],
                primary_hover: [0x7a2a48, 0xf7b6d0],
                primary_active: [0x67253d, 0xffd1e4],
                hover: [0xf8eaef, 0x3e2534],
                selected: [0xf3dee7, 0x522f42],
                selected_foreground: [0x6b2344, 0xfbd4e6],
                focus: [0x30121e, 0xffc3de],
            },
            ThemePalette::Ink => Self {
                background: [0xfafafa, 0x181818],
                sidebar: [0xededed, 0x222222],
                toolbar: [0xf4f4f4, 0x292929],
                foreground: [0x222222, 0xefefef],
                muted_foreground: [0x535353, 0xc2c2c2],
                border: [0xdcdcdc, 0x363636],
                input: [0x777777, 0x8d8d8d],
                primary: [0x393939, 0xdbdbdb],
                primary_foreground: [0xffffff, 0x191919],
                primary_hover: [0x2f2f2f, 0xe7e7e7],
                primary_active: [0x232323, 0xf3f3f3],
                hover: [0xededed, 0x2a2a2a],
                selected: [0xe4e4e4, 0x373737],
                selected_foreground: [0x242424, 0xe9e9e9],
                focus: [0x1b1b1b, 0xe1e1e1],
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        HIDDEN_FILE_OPACITY, HIDDEN_IGNORED_FILE_OPACITY, IGNORED_FILE_FOREGROUND,
        IGNORED_FILE_OPACITY, OPTIONS, Palette, StatusTone, change_file_rgb, file_tree_row_colors,
        status_rgb,
    };
    use crate::git::diff::FileStatus;
    use gpui_kit::{Hsla, Rgba, rgb};
    use std::collections::BTreeSet;

    const CHANGE_FILE_STATUSES: [Option<FileStatus>; 8] = [
        Some(FileStatus::Added),
        Some(FileStatus::Deleted),
        Some(FileStatus::Modified),
        Some(FileStatus::Renamed),
        Some(FileStatus::Copied),
        Some(FileStatus::TypeChanged),
        Some(FileStatus::Unmerged),
        None,
    ];

    fn channels(color: u32) -> [f64; 3] {
        [16, 8, 0].map(|shift| f64::from((color >> shift) & 0xff) / 255.0)
    }

    fn luminance(rgb: [f64; 3]) -> f64 {
        rgb.into_iter()
            .zip([0.2126, 0.7152, 0.0722])
            .map(|(channel, weight)| {
                let linear = if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                };
                linear * weight
            })
            .sum()
    }

    #[test]
    fn code_colors_are_distinct_and_readable_in_both_editor_themes() {
        use gpui_kit::component::highlighter::HighlightTheme;
        for (dark, theme) in [
            (false, HighlightTheme::default_light()),
            (true, HighlightTheme::default_dark()),
        ] {
            let mut syntax = theme.style.syntax.clone();
            super::editor_colors(&mut syntax, dark);
            let brightness = |color: Hsla| {
                let c = Rgba::from(color);
                luminance([c.r.into(), c.g.into(), c.b.into()])
            };
            let mut colors = BTreeSet::new();
            for name in ["comment", "keyword", "string", "number", "function", "type"] {
                let color = syntax.style(name).unwrap().color.unwrap();
                let fg = brightness(color);
                assert!(colors.insert(fg.to_bits()), "{name}");
                for background in [
                    theme.style.editor_background,
                    theme.style.editor_active_line,
                ]
                .into_iter()
                .flatten()
                {
                    let bg = brightness(background);
                    assert!(
                        (bg.max(fg) + 0.05) / (bg.min(fg) + 0.05) >= 4.5,
                        "{name}, dark={dark}"
                    );
                }
            }
        }
    }

    #[test]
    fn hidden_and_ignored_file_names_remain_readable() {
        for (name, palette) in OPTIONS {
            let colors = Palette::for_theme(palette);
            for (mode, ignored) in IGNORED_FILE_FOREGROUND.into_iter().enumerate() {
                for surface in [colors.sidebar, colors.hover, colors.selected] {
                    let rgb = channels(surface[mode]);
                    let background = luminance(rgb);
                    for (color, opacity) in [
                        (colors.foreground[mode], HIDDEN_FILE_OPACITY),
                        (ignored, IGNORED_FILE_OPACITY),
                        (ignored, HIDDEN_IGNORED_FILE_OPACITY),
                    ] {
                        let foreground = channels(color);
                        let opacity = f64::from(opacity);
                        let blended = luminance(std::array::from_fn(|i| {
                            foreground[i] * opacity + rgb[i] * (1.0 - opacity)
                        }));
                        let ratio =
                            (background.max(blended) + 0.05) / (background.min(blended) + 0.05);
                        assert!(ratio >= 4.5, "{name}, mode {mode}, {ratio:.2}:1");
                    }
                }
            }
        }
    }

    #[test]
    fn file_tree_pointer_states_preserve_label_and_indicator_contrast() {
        let lightness = |color: Hsla| {
            let color = Rgba::from(color);
            luminance([color.r, color.g, color.b].map(f64::from))
        };
        for (name, palette) in OPTIONS {
            let palette = Palette::for_theme(palette);
            for mode in 0..2 {
                let hsla = |color| Hsla::from(rgb(color));
                let sidebar = palette.sidebar[mode];
                let tint = hsla(palette.foreground[mode]);
                let ring = hsla(palette.focus[mode]);
                let marker = hsla(palette.primary[mode]);
                let ignored = hsla(IGNORED_FILE_FOREGROUND[mode]);
                let check_states = |surface, foreground: Hsla, ignored| {
                    for current in [false, true] {
                        let [idle, hover, pressed] =
                            file_tree_row_colors(hsla(surface), tint, current, ignored);
                        assert_ne!(idle, hover, "{name}, mode {mode}");
                        assert_ne!(hover, pressed, "{name}, mode {mode}");
                        for fill in [idle, hover, pressed] {
                            let background = lightness(fill);
                            for (color, minimum) in [(foreground, 4.5), (ring, 3.0), (marker, 3.0)]
                            {
                                let ink = lightness(fill.blend(color));
                                let ratio =
                                    (background.max(ink) + 0.05) / (background.min(ink) + 0.05);
                                assert!(
                                    ratio >= minimum,
                                    "{name}, mode {mode}, {surface:#06x}: {ratio:.2}:1 < {minimum}"
                                );
                            }
                        }
                    }
                };
                check_states(sidebar, tint.opacity(HIDDEN_FILE_OPACITY), false);
                check_states(sidebar, ignored.opacity(HIDDEN_IGNORED_FILE_OPACITY), true);
                for status in CHANGE_FILE_STATUSES {
                    let (bg, fg) = change_file_rgb(status, mode == 1, &palette);
                    check_states(bg, hsla(fg), false);
                }
            }
        }
    }

    #[test]
    fn composited_focus_ring_has_contrast_on_each_palette_surface() {
        for (name, palette) in OPTIONS {
            let colors = Palette::for_theme(palette);
            for mode in 0..2 {
                let ring = channels(colors.focus[mode]);
                for surface in [
                    colors.background,
                    colors.sidebar,
                    colors.toolbar,
                    colors.hover,
                    colors.selected,
                ] {
                    let rgb = channels(surface[mode]);
                    let background = luminance(rgb);
                    let blended = luminance(std::array::from_fn(|i| (ring[i] + rgb[i]) * 0.5));
                    let ratio = (background.max(blended) + 0.05) / (background.min(blended) + 0.05);
                    assert!(ratio >= 3.0, "{name}, mode {mode}: {ratio:.2}:1");
                }
            }
        }
    }

    #[test]
    fn status_colors_meet_text_contrast_ratio() {
        for tone in [StatusTone::Success, StatusTone::Danger, StatusTone::Warning] {
            for dark in [false, true] {
                let (bg, fg, _) = status_rgb(tone, dark);
                let l1 = luminance(channels(bg));
                let l2 = luminance(channels(fg));
                let ratio = (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05);
                assert!(ratio >= 4.5, "{tone:?} dark={dark}: {ratio:.2}:1");
            }
        }
    }

    #[test]
    fn change_statuses_do_not_share_foregrounds_or_backgrounds() {
        for (name, palette) in OPTIONS {
            let palette = Palette::for_theme(palette);
            for dark in [false, true] {
                let mut backgrounds = BTreeSet::new();
                let mut foregrounds = BTreeSet::new();
                for status in CHANGE_FILE_STATUSES {
                    let (bg, fg) = change_file_rgb(status, dark, &palette);
                    assert!(
                        backgrounds.insert(bg),
                        "{name}, dark={dark}, {status:?}: duplicate background"
                    );
                    assert!(
                        foregrounds.insert(fg),
                        "{name}, dark={dark}, {status:?}: duplicate foreground"
                    );
                }
            }
        }
    }

    #[test]
    fn each_change_status_has_its_own_pair_in_every_theme() {
        for status in CHANGE_FILE_STATUSES {
            for dark in [false, true] {
                let pairs: BTreeSet<_> = OPTIONS
                    .map(|(_, palette)| change_file_rgb(status, dark, &Palette::for_theme(palette)))
                    .into_iter()
                    .collect();
                assert_eq!(pairs.len(), OPTIONS.len(), "{status:?}, dark={dark}");
            }
        }
    }

    #[test]
    fn change_status_rows_have_readable_text_and_outlines_in_each_palette() {
        for (name, palette) in OPTIONS {
            let colors = Palette::for_theme(palette);
            for mode in 0..2 {
                for status in CHANGE_FILE_STATUSES {
                    let (bg, fg) = change_file_rgb(status, mode == 1, &colors);
                    for (color, minimum) in [
                        (fg, 4.5),
                        (colors.focus[mode], 3.0),
                        (colors.primary[mode], 3.0),
                        (colors.input[mode], 3.0),
                    ] {
                        let a = luminance(channels(bg));
                        let b = luminance(channels(color));
                        let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                        assert!(
                            ratio >= minimum,
                            "{name}, mode {mode}, {status:?}: {ratio:.2}:1"
                        );
                    }
                }
            }
        }
    }
}
