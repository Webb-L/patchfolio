# GPUI Base 0.12.0

This is the source of the crates.io `gpui-base` 0.12.0 package, from [gpui-kit 7fa360a](https://github.com/longbridge/gpui-kit/tree/7fa360ad951364126c9d76b4842e2765b054c19f/crates/base). The upstream license is in `LICENSE-APACHE`.

Patchfolio opts into estimated block heights for Markdown previews. The scrollable TextView measures the viewport and nearby blocks, while estimates let the scrollbar reach blocks whose actual heights are still unknown. Full measurement remains the default. Stateless TextView also supplies its parser extensions on creation so opening a preview does not parse the same document first with default extensions. Replace this patch when the dependency offers equivalent behavior.

TextView can use a caller-owned focus handle so a preview can receive keyboard shortcuts as soon as its mode is activated.

EditorState can show a read-only annotation at the end of the caret's logical line without inserting it into the buffer. Patchfolio uses it for inline Git blame.

The macOS accessibility forwarders keep VoiceOver focused on the active control when keyboard focus moves. The 0.12.0 release exports `A11yDisabledExt` for component menu items.
