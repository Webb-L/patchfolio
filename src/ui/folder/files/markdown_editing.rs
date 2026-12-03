use super::*;
use gpui_kit::component::{menu::PopupMenu, separator::Separator};

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Heading,
    Bold,
    Italic,
    Strike,
    Code,
    Link,
    List,
    Command,
}

impl Format {
    const ALL: [Self; 8] = [
        Self::Bold,
        Self::Italic,
        Self::Strike,
        Self::Code,
        Self::Heading,
        Self::List,
        Self::Link,
        Self::Command,
    ];

    fn controls(self) -> (&'static str, assets::IconName) {
        match self {
            Self::Heading => ("files_md_heading", assets::IconName::Heading),
            Self::Bold => ("files_md_bold", assets::IconName::Bold),
            Self::Italic => ("files_md_italic", assets::IconName::Italic),
            Self::Strike => ("files_md_strike", assets::IconName::Strikethrough),
            Self::Code => ("files_md_code", assets::IconName::Code),
            Self::Link => ("files_md_link", assets::IconName::Link),
            Self::List => ("files_md_list", assets::IconName::List),
            Self::Command => ("files_md_command", assets::IconName::Terminal),
        }
    }

    fn markup(self, text: &str) -> String {
        match self {
            Self::Heading => format!("## {text}"),
            Self::Bold => format!("**{text}**"),
            Self::Italic => format!("*{text}*"),
            Self::Strike => format!("~~{text}~~"),
            Self::Code => {
                let fence = backtick_fence(text, 1);
                let pad = if text.starts_with('`') || text.ends_with('`') {
                    " "
                } else {
                    ""
                };
                format!("{fence}{pad}{text}{pad}{fence}")
            }
            Self::Link => format!("[{text}](https://)"),
            Self::List => text
                .split('\n')
                .map(|line| format!("- {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
            Self::Command => {
                let fence = backtick_fence(text, 3);
                let marker = if cfg!(windows) {
                    "run-powershell"
                } else {
                    "run-sh"
                };
                format!("\n{fence}{marker}\n{text}\n{fence}\n")
            }
        }
    }
}

fn backtick_fence(text: &str, minimum: usize) -> String {
    let longest = text.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    "`".repeat((longest + 1).max(minimum))
}

impl FolderView {
    fn markdown_format_enabled(&self) -> bool {
        !self.file_navigation_busy() && self.files.read.is_none()
    }

    fn format_markdown(
        &mut self,
        format: Format,
        selection: Option<&Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.markdown_format_enabled()
            || self.files.markdown.mode.visible(w) == Mode::Preview
            || !self
                .files
                .document
                .as_ref()
                .is_some_and(|doc| markdown_path(&doc.path))
        {
            return false;
        }
        self.files.editor().update(cx, |editor, cx| {
            if selection.is_some_and(|range| *range != editor.selected_range()) {
                return false;
            }
            let selected = editor.selected_text().to_string();
            editor.replace(format.markup(&selected), w, cx);
            if format == Format::Command && selected.is_empty() {
                let position = editor.cursor_position();
                editor.set_cursor_position(
                    Position::new(position.line.saturating_sub(2), 0),
                    w,
                    cx,
                );
            }
            editor.focus(w, cx);
            true
        })
    }

    fn markdown_format_tools(
        &self,
        mut toolbar: Toolbar,
        enabled: bool,
        selection: Option<&Range<usize>>,
        cx: &Context<Self>,
    ) -> Toolbar {
        let format_focus = &self
            .files
            .fields
            .as_ref()
            .expect("files initialized")
            .markdown_format_focus;
        for format in Format::ALL {
            let (key, icon) = format.controls();
            let expected = selection.cloned();
            toolbar = toolbar.child(
                file_icon_button(key, key, icon)
                    .small()
                    .when(selection.is_some() && format == Format::Bold, |button| {
                        button.track_focus(format_focus)
                    })
                    .disabled(!enabled)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.format_markdown(format, expected.as_ref(), w, cx);
                    })),
            );
        }
        toolbar
    }

    pub(super) fn markdown_edit_tools(
        &self,
        toolbar: Toolbar,
        edit: bool,
        cx: &Context<Self>,
    ) -> Toolbar {
        let toolbar = toolbar.child(Separator::vertical().w(px(1.)).h(px(18.)).mx_1());
        self.markdown_format_tools(toolbar, edit && self.markdown_format_enabled(), None, cx)
    }

    pub(in crate::ui::folder::files) fn markdown_edit_menu(
        mut menu: PopupMenu,
        readonly: bool,
        owner: &WeakEntity<Self>,
    ) -> PopupMenu {
        for format in Format::ALL {
            menu = menu.item(context_menu::target_item(
                message(format.controls().0),
                !readonly,
                owner.clone(),
                move |this, w, cx| this.format_markdown(format, None, w, cx),
            ));
        }
        menu
    }

    pub(super) fn markdown_editor(
        &self,
        editor: AnyElement,
        w: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let fields = self.files.fields.as_ref().expect("files initialized");
        let state = fields.editor.read(cx);
        let selection = state.selected_range();
        let format_focus = fields.markdown_format_focus.clone();
        let mut pane = div()
            .id("files-markdown-editor-pane")
            .track_focus(&fields.markdown_focus)
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(editor);
        if selection.is_empty()
            || !fields.markdown_focus.contains_focused(w, cx)
            || !self.markdown_format_enabled()
            || context_menu::is_open(w, cx)
        {
            return pane.into_any_element();
        }
        let toolbar = Toolbar::new("files-markdown-selection-tools")
            .aria_label(message("files_md_selection"))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .p_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .shadow_md();
        let toolbar = self.markdown_format_tools(toolbar, true, Some(&selection), cx);
        let editor = fields.editor.clone();
        pane = pane
            .capture_key_down(move |event, w, cx| {
                if event.keystroke.key == "f10" && event.keystroke.modifiers.alt {
                    w.focus(&format_focus, cx);
                    cx.stop_propagation();
                }
            })
            .child(
                canvas(
                    move |pane, w, cx| {
                        // This sibling prepaints after the editor, so layout follows the current scroll and selection.
                        let inset = pane.inset(px(6.));
                        if inset.is_empty() {
                            return;
                        }
                        let caret = editor
                            .read(cx)
                            .prepaint_caret_geometry()
                            .map(|geometry| {
                                let mut caret = geometry.cursor_bounds();
                                caret.origin.y += geometry.scroll_offset().y;
                                caret
                            })
                            .filter(|caret| pane.contains(&caret.origin));
                        let mut popup = toolbar.max_w(inset.size.width).into_any_element();
                        let popup_size = popup.layout_as_root(
                            size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                            w,
                            cx,
                        );
                        let anchor = caret.map_or(inset.origin, |caret| {
                            let above = caret.top() - popup_size.height - px(4.);
                            let y = if above >= inset.top() {
                                above
                            } else {
                                caret.bottom() + px(4.)
                            };
                            point(caret.left(), y)
                        });
                        let origin = point(
                            anchor.x.clamp(
                                inset.left(),
                                (inset.right() - popup_size.width).max(inset.left()),
                            ),
                            anchor.y.clamp(
                                inset.top(),
                                (inset.bottom() - popup_size.height).max(inset.top()),
                            ),
                        );
                        w.defer_draw(popup, origin, gpui_kit::base::POPUP_PRIORITY, None);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            );
        pane.into_any_element()
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn formatting_tools_load_their_icons_from_the_app_bundle() {
    use crate::ui::icons::AppIcons;
    use gpui_kit::AssetSource;

    for format in Format::ALL {
        let path = format.controls().1.path();
        assert!(AppIcons.load(&path).unwrap().is_some(), "missing {path}");
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn command_format_preserves_body_and_uses_explicit_marker() {
    let body = "printf '%s\\n' '```'";
    let source = Format::Command.markup(body);
    let block = current_block(&source, 1).expect("inserted command block should be runnable");
    assert_eq!(block.command, body);
    let fence = if cfg!(windows) {
        "\n````run-powershell\n"
    } else {
        "\n````run-sh\n"
    };
    assert!(source.starts_with(fence));
}
