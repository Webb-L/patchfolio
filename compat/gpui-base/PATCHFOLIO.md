# GPUI Base 0.11.0

This is the source of the crates.io `gpui-base` 0.11.0 package, from [gpui-kit e97fe43](https://github.com/longbridge/gpui-kit/tree/e97fe438129c5e4ccab504f2e6fafd9a4e396bba/crates/base). The upstream license is in `LICENSE-APACHE`.

Patchfolio opts into estimated block heights for Markdown previews. The scrollable TextView measures the viewport and nearby blocks, while estimates let the scrollbar reach blocks whose actual heights are still unknown. Full measurement remains the default. Stateless TextView also supplies its parser extensions on creation so opening a preview does not parse the same document first with default extensions. Replace this patch when the dependency offers equivalent behavior.

TextView can use a caller-owned focus handle so a preview can receive keyboard shortcuts as soon as its mode is activated.

Patchfolio exposes the existing disabled accessibility extension so [GPUI Component menu items](../gpui-component/PATCHFOLIO.md) can reuse it on their root node.
