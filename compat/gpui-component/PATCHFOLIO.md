# GPUI Component 0.11.0

这是 crates.io 上 `gpui-component` 0.11.0 的源码，对应 [gpui-kit e97fe43](https://github.com/longbridge/gpui-kit/tree/e97fe438129c5e4ccab504f2e6fafd9a4e396bba/crates/component)。许可证见 `LICENSE-APACHE`。

`src/menu/menu_item.rs` 复用 GPUI Base 的禁用状态扩展，给原有菜单节点发布禁用状态，供平台辅助功能读取。Linux 通过 [AccessKit AT-SPI 本地补丁](../accesskit-atspi-common/PATCHFOLIO.md) 将该标记转换为原生状态。上游采用等效实现后可移除本地补丁。
