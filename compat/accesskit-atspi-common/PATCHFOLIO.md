# AccessKit AT-SPI Common 0.19.1

这是 crates.io 上 `accesskit_atspi_common` 0.19.1 的源码，对应 [accesskit c88605b9](https://github.com/AccessKit/accesskit/tree/c88605b96d04431f9c3c792464a0f2f253480e94/platforms/atspi-common)。本目录保留该版本的 Apache、MIT 和 Chromium 许可证。

`src/node.rs` 将 `Enabled` 和 `Sensitive` 状态限定到启用的控件，使 AT-SPI 能读出普通 `MenuItem` 的禁用状态。原有 `ReadOnly` 映射保留。菜单节点的禁用标记来自 [`gpui-component` 本地补丁](../gpui-component/PATCHFOLIO.md)。上游采用等效映射后可移除本地补丁。
